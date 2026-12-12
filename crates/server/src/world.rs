//! The roots of the window, their indexes, the dependencies and the open documents.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::index::{self, Index, ModId};
use crate::layout::{self, Dep};
use crate::offset::to_usize;

/// A root: a repository, or a Cargo workspace. Each lookup stays in one root.
pub struct Root {
    /// The crates of `Cargo.lock`, by the name that a path uses.
    pub deps: BTreeMap<String, Dep>,
    pub dir: PathBuf,
    pub index: Rc<Index>,
}

/// The index of a request: a root of the window, or a dependency.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Src {
    Dep(u32),
    Root(u32),
}

pub struct World {
    deps: RefCell<DepStore>,
    /// The open files of dependencies whose text differs from the disk: their index comes from
    /// the disk, so a position in them has no safe answer.
    dirty_deps: HashSet<PathBuf>,
    /// The text of the open documents: it replaces the text on disk.
    overlays: BTreeMap<PathBuf, String>,
    /// The source folders of the Cargo registry.
    registries: Vec<PathBuf>,
    roots: Vec<Root>,
}

impl World {
    /// Indexes a folder as a root.
    pub fn add_root(&mut self, dir: &Path) -> u32 {
        match self.roots.iter().position(|root| return root.dir == dir) {
            None => {}
            Some(found) => return u32::try_from(found).unwrap_or(0),
        }
        let mut index = Index::build(&index::rust_files(dir), false);
        let texts = |path: &Path| return text_of(&self.overlays, path);
        for (path, text) in &self.overlays {
            if path.starts_with(dir) {
                index.update_file(path, text.clone(), &texts);
            }
        }
        let id = u32::try_from(self.roots.len()).unwrap_or(0);
        self.roots.push(Root {
            deps: layout::dependencies(dir, &self.registries),
            dir: dir.to_path_buf(),
            index: Rc::new(index),
        });
        return id;
    }

    /// Closes a document: the index gets the text on disk again.
    pub fn close(&mut self, path: &Path) {
        self.dirty_deps.remove(path);
        self.overlays.remove(path);
        self.reload(path);
    }

    /// The crate root of a dependency of a root. It indexes the dependency on first use.
    pub fn dep_crate(&self, root: u32, name: &str) -> Option<(Src, ModId)> {
        let dep = match self
            .roots
            .get(to_usize(root))
            .and_then(|info| return info.deps.get(name))
        {
            None => return None,
            Some(dep) => dep,
        };
        let mut store = self.deps.borrow_mut();
        let id = match store.id(&dep.dir) {
            None => return None,
            Some(id) => id,
        };
        let index = match store.indexes.get(to_usize(id)) {
            None => return None,
            Some(index) => index,
        };
        return index
            .crate_named(&dep.lib)
            .or_else(|| return index.library())
            .map(|module| return (Src::Dep(id), module));
    }

    /// The root of a file. It indexes the root on first use. A file of a dependency gets no
    /// root: its requests go to the root that uses the dependency.
    pub fn ensure_root(&mut self, file: &Path) -> Option<u32> {
        match self.root_of(file) {
            None => {}
            Some(root) => return Some(root),
        }
        if self.dep_root(file).is_some() {
            return None;
        }
        return Some(self.add_root(&layout::root_of(file)));
    }

    pub fn index(&self, src: Src) -> Option<Rc<Index>> {
        match src {
            Src::Dep(id) => return self.deps.borrow().indexes.get(to_usize(id)).cloned(),
            Src::Root(id) => {
                return self
                    .roots
                    .get(to_usize(id))
                    .map(|root| return Rc::clone(&root.index));
            }
        }
    }

    /// Indexes every dependency of every root. Only the measurement uses it.
    pub fn index_all_dependencies(&self) {
        for (root, info) in self.roots.iter().enumerate() {
            let root = u32::try_from(root).unwrap_or(0);
            for name in info.deps.keys() {
                self.dep_crate(root, name);
            }
        }
    }

    /// The number of indexed dependencies.
    pub fn indexed_dependencies(&self) -> usize {
        return self.deps.borrow().indexes.len();
    }

    /// The root and the index of a file: a file of a root, or of a dependency of a root.
    pub fn locate(&self, file: &Path) -> Option<(u32, Src)> {
        match self.root_of(file) {
            None => {}
            Some(root) => return Some((root, Src::Root(root))),
        }
        if self.dirty_deps.contains(file) {
            return None;
        }
        let (root, dir) = match self.dep_root(file) {
            None => return None,
            Some(value) => value,
        };
        let id = match self.deps.borrow_mut().id(&dir) {
            None => return None,
            Some(id) => id,
        };
        return Some((root, Src::Dep(id)));
    }

    /// Opens or changes a document.
    pub fn open(&mut self, path: &Path, text: String) {
        // A file of a dependency keeps the text on disk: its index comes from the disk.
        let root = match self.ensure_root(path) {
            None => {
                self.dirty_deps.remove(path);
                let same = fs::read_to_string(path)
                    .is_ok_and(|disk| return normalized(&disk) == normalized(&text));
                if !same {
                    self.dirty_deps.insert(path.to_path_buf());
                }
                return;
            }
            Some(root) => root,
        };
        self.overlays.insert(path.to_path_buf(), text.clone());
        self.update(root, path, Some(text));
    }

    /// Indexes a file again from the disk, or removes it when it is gone.
    pub fn reload(&mut self, path: &Path) {
        if self.overlays.contains_key(path) {
            return;
        }
        let root = match self.root_of(path) {
            None => return,
            Some(root) => root,
        };
        let text = fs::read_to_string(path).ok();
        self.update(root, path, text);
    }

    /// Reads the dependencies of the root of a `Cargo.toml` or a `Cargo.lock` again.
    pub fn reload_dependencies(&mut self, manifest: &Path) {
        let root = match self.root_of(manifest) {
            None => return,
            Some(root) => root,
        };
        let deps = match self.roots.get(to_usize(root)) {
            None => return,
            Some(info) => layout::dependencies(&info.dir, &self.registries),
        };
        match self.roots.get_mut(to_usize(root)) {
            None => {}
            Some(info) => {
                info.deps = deps;
            }
        }
    }

    /// The deepest root that holds the file.
    pub fn root_of(&self, file: &Path) -> Option<u32> {
        let (id, _) = match self
            .roots
            .iter()
            .enumerate()
            .filter(|(_, root)| return file.starts_with(&root.dir))
            .max_by_key(|(_, root)| return root.dir.components().count())
        {
            None => return None,
            Some(value) => value,
        };
        return u32::try_from(id).ok();
    }

    /// The roots, in the order of their ids.
    #[must_use]
    pub fn roots(&self) -> &[Root] {
        return &self.roots;
    }

    /// The text of a file of an index: the open document, or the file on disk.
    pub fn text(&self, path: &Path) -> Option<String> {
        return text_of(&self.overlays, path);
    }

    /// A world with its own source folders for the registry.
    #[must_use]
    pub fn with_registries(registries: Vec<PathBuf>) -> Self {
        return Self {
            deps: RefCell::default(),
            dirty_deps: HashSet::new(),
            overlays: BTreeMap::new(),
            registries,
            roots: Vec::new(),
        };
    }

    /// A root that uses the dependency of a file, and the folder of this dependency.
    fn dep_root(&self, file: &Path) -> Option<(u32, PathBuf)> {
        return self.roots.iter().enumerate().find_map(|(root, info)| {
            let dep = match info
                .deps
                .values()
                .find(|dep| return file.starts_with(&dep.dir))
            {
                None => return None,
                Some(dep) => dep,
            };
            return u32::try_from(root)
                .ok()
                .map(|id| return (id, dep.dir.clone()));
        });
    }

    fn update(&mut self, root: u32, path: &Path, text: Option<String>) {
        let overlays = &self.overlays;
        let texts = |other: &Path| return text_of(overlays, other);
        let info = match self.roots.get_mut(to_usize(root)) {
            None => return,
            Some(info) => info,
        };
        let index = match Rc::get_mut(&mut info.index) {
            None => return,
            Some(index) => index,
        };
        match text {
            None => index.remove_file(path, &texts),
            Some(text) => index.update_file(path, text, &texts),
        }
    }
}

impl Default for World {
    fn default() -> Self {
        return Self::with_registries(layout::registry_folders());
    }
}

/// The indexes of the dependencies. The server indexes a dependency when a path names it.
#[derive(Default)]
struct DepStore {
    by_dir: HashMap<PathBuf, u32>,
    indexes: Vec<Rc<Index>>,
}

impl DepStore {
    /// The id of the index of a dependency folder. It indexes the folder on first use.
    fn id(&mut self, dir: &Path) -> Option<u32> {
        match self.by_dir.get(dir) {
            None => {}
            Some(id) => return Some(*id),
        }
        // The library only: not the tests, the examples or the build script of the package.
        let skipped =
            ["benches", "build.rs", "examples", "tests"].map(|name| return dir.join(name));
        let files: Vec<PathBuf> = index::rust_files(&layout::library_dir(dir))
            .into_iter()
            .filter(|file| return !skipped.iter().any(|skip| return file.starts_with(skip)))
            .collect();
        let id = match u32::try_from(self.indexes.len()).ok() {
            None => return None,
            Some(id) => id,
        };
        self.indexes.push(Rc::new(Index::build(&files, true)));
        self.by_dir.insert(dir.to_path_buf(), id);
        return Some(id);
    }
}

/// A text without a BOM and with LF line ends: the editor can change both.
fn normalized(text: &str) -> String {
    return text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
}

/// The text of a file: the open document, or the file on disk.
fn text_of(overlays: &BTreeMap<PathBuf, String>, path: &Path) -> Option<String> {
    match overlays.get(path) {
        None => {}
        Some(text) => return Some(text.clone()),
    }
    return fs::read_to_string(path).ok();
}
