//! The roots of the window, their indexes, the dependencies and the open documents.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::index::{self, Index, ModId};
use crate::layout::{self, Dep};

/// The indexes of the dependencies. The server indexes a dependency when a path names it.
#[derive(Default)]
pub struct DepStore {
    by_dir: HashMap<PathBuf, u32>,
    indexes: Vec<Rc<Index>>,
}

impl DepStore {
    /// The id of the index of a dependency folder. It indexes the folder on first use.
    fn id(&mut self, dir: &Path) -> Option<u32> {
        if let Some(id) = self.by_dir.get(dir) {
            return Some(*id);
        }
        // The library only: not the tests, the examples or the build script of the package.
        let skipped = ["benches", "build.rs", "examples", "tests"].map(|name| dir.join(name));
        let files: Vec<PathBuf> = index::rust_files(&layout::library_dir(dir))
            .into_iter()
            .filter(|file| !skipped.iter().any(|skip| file.starts_with(skip)))
            .collect();
        let id = u32::try_from(self.indexes.len()).ok()?;
        self.indexes.push(Rc::new(Index::build(&files, true)));
        self.by_dir.insert(dir.to_path_buf(), id);
        Some(id)
    }
}

/// A root: a repository, or a Cargo workspace. Each lookup stays in one root.
pub struct Root {
    /// The crates of `Cargo.lock`, by the name that a path uses.
    pub deps: HashMap<String, Dep>,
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
    pub deps: RefCell<DepStore>,
    /// The open files of dependencies whose text differs from the disk: their index comes from
    /// the disk, so a position in them has no safe answer.
    dirty_deps: HashSet<PathBuf>,
    /// The text of the open documents: it replaces the text on disk.
    pub overlays: HashMap<PathBuf, String>,
    /// The source folders of the Cargo registry. The tests use their own folders.
    pub registries: Vec<PathBuf>,
    pub roots: Vec<Root>,
}

impl World {
    /// Indexes a folder as a root.
    pub fn add_root(&mut self, dir: &Path) -> u32 {
        if let Some(found) = self.roots.iter().position(|root| root.dir == dir) {
            return u32::try_from(found).unwrap_or(0);
        }
        let mut index = Index::build(&index::rust_files(dir), false);
        let texts = |path: &Path| text_of(&self.overlays, path);
        for (path, text) in &self.overlays {
            if path.starts_with(dir) {
                index.update_file(path, text.clone(), &texts);
            }
        }
        self.roots.push(Root {
            deps: layout::dependencies(dir, &self.registries),
            dir: dir.to_path_buf(),
            index: Rc::new(index),
        });
        u32::try_from(self.roots.len() - 1).unwrap_or(0)
    }

    /// Closes a document: the index gets the text on disk again.
    pub fn close(&mut self, path: &Path) {
        self.dirty_deps.remove(path);
        self.overlays.remove(path);
        self.reload(path);
    }

    /// The crate root of a dependency of a root. It indexes the dependency on first use.
    pub fn dep_crate(&self, root: u32, name: &str) -> Option<(Src, ModId)> {
        let dep = self.roots.get(root as usize)?.deps.get(name)?;
        let mut store = self.deps.borrow_mut();
        let id = store.id(&dep.dir)?;
        let index = store.indexes.get(id as usize)?;
        let module = index.crate_named(&dep.lib).or_else(|| {
            index
                .crates
                .iter()
                .find(|info| info.lib)
                .map(|info| info.root)
        })?;
        Some((Src::Dep(id), module))
    }

    /// The root of a file. It indexes the root on first use. A file of a dependency gets no
    /// root: its requests go to the root that uses the dependency.
    pub fn ensure_root(&mut self, file: &Path) -> Option<u32> {
        if let Some(root) = self.root_of(file) {
            return Some(root);
        }
        if self.dep_root(file).is_some() {
            return None;
        }
        Some(self.add_root(&layout::root_of(file)))
    }

    pub fn index(&self, src: Src) -> Option<Rc<Index>> {
        match src {
            Src::Dep(id) => self.deps.borrow().indexes.get(id as usize).cloned(),
            Src::Root(id) => self
                .roots
                .get(id as usize)
                .map(|root| Rc::clone(&root.index)),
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
        self.deps.borrow().indexes.len()
    }

    /// The root and the index of a file: a file of a root, or of a dependency of a root.
    pub fn locate(&self, file: &Path) -> Option<(u32, Src)> {
        if let Some(root) = self.root_of(file) {
            return Some((root, Src::Root(root)));
        }
        if self.dirty_deps.contains(file) {
            return None;
        }
        let (root, dir) = self.dep_root(file)?;
        let id = self.deps.borrow_mut().id(&dir)?;
        Some((root, Src::Dep(id)))
    }

    /// Opens or changes a document.
    pub fn open(&mut self, path: &Path, text: String) {
        // A file of a dependency keeps the text on disk: its index comes from the disk.
        let root = match self.ensure_root(path) {
            None => {
                self.dirty_deps.remove(path);
                let same = std::fs::read_to_string(path)
                    .is_ok_and(|disk| normalized(&disk) == normalized(&text));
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
        let text = std::fs::read_to_string(path).ok();
        self.update(root, path, text);
    }

    /// Reads the dependencies of the root of a `Cargo.toml` or a `Cargo.lock` again.
    pub fn reload_dependencies(&mut self, manifest: &Path) {
        let root = match self.root_of(manifest) {
            None => return,
            Some(root) => root,
        };
        let deps = match self.roots.get(root as usize) {
            None => return,
            Some(info) => layout::dependencies(&info.dir, &self.registries),
        };
        if let Some(info) = self.roots.get_mut(root as usize) {
            info.deps = deps;
        }
    }

    /// The deepest root that holds the file.
    pub fn root_of(&self, file: &Path) -> Option<u32> {
        self.roots
            .iter()
            .enumerate()
            .filter(|(_, root)| file.starts_with(&root.dir))
            .max_by_key(|(_, root)| root.dir.components().count())
            .and_then(|(id, _)| u32::try_from(id).ok())
    }

    /// The text of a file of an index: the open document, or the file on disk.
    pub fn text(&self, path: &Path) -> Option<String> {
        text_of(&self.overlays, path)
    }

    /// A root that uses the dependency of a file, and the folder of this dependency.
    fn dep_root(&self, file: &Path) -> Option<(u32, PathBuf)> {
        self.roots.iter().enumerate().find_map(|(root, info)| {
            let dep = info.deps.values().find(|dep| file.starts_with(&dep.dir))?;
            Some((u32::try_from(root).ok()?, dep.dir.clone()))
        })
    }

    fn update(&mut self, root: u32, path: &Path, text: Option<String>) {
        let overlays = &self.overlays;
        let texts = |path: &Path| text_of(overlays, path);
        let info = match self.roots.get_mut(root as usize) {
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
        World {
            deps: RefCell::default(),
            dirty_deps: HashSet::new(),
            overlays: HashMap::new(),
            registries: layout::registry_folders(),
            roots: Vec::new(),
        }
    }
}

/// A text without a BOM and with LF line ends: the editor can change both.
fn normalized(text: &str) -> String {
    text.trim_start_matches('\u{feff}').replace("\r\n", "\n")
}

/// The text of a file: the open document, or the file on disk.
fn text_of(overlays: &HashMap<PathBuf, String>, path: &Path) -> Option<String> {
    if let Some(text) = overlays.get(path) {
        return Some(text.clone());
    }
    std::fs::read_to_string(path).ok()
}
