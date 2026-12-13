//! The permanent index of names of one root, or of one dependency.
//!
//! It keeps the declarations, the `use` items, the `impl` blocks and, for a root, each
//! identifier. It keeps no syntax tree: a request parses the files again.

use std::collections::HashMap;
use std::fs;
use std::mem;
use std::path::{Path, PathBuf};
use std::thread;

use tree_sitter::Node;

use crate::console;
use crate::layout::{self, Layout};
use crate::offset::{to_u32, to_usize};
use crate::parse;

/// The items that the index takes from a block. A `use` item or a macro of a block would be
/// visible in all the module.
const BLOCK_ITEMS: &[&str] = &[
    "const_item",
    "enum_item",
    "function_item",
    "impl_item",
    "static_item",
    "struct_item",
    "trait_item",
    "type_item",
    "union_item",
];

/// The text of a file: the open document, or the file on disk.
pub type Texts<'text> = dyn Fn(&Path) -> Option<String> + 'text;

/// A crate of the index.
#[derive(Debug)]
pub struct CrateInfo {
    pub lib: bool,
    pub name: String,
    /// The folder of the Cargo package: the name fallbacks stay in it.
    pub package: PathBuf,
    pub root: ModId,
}

/// A declaration: an item, a field, a variant or an associated item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decl {
    /// The end of the name, in bytes.
    pub end: u32,
    pub file: FileId,
    /// True for an item in a block, and for its members. `Resolver::is_confined` tells if the
    /// block is the only place that can name it.
    pub in_block: bool,
    pub kind: Kind,
    pub module: ModId,
    pub name: Name,
    /// The type of an `impl` or of a field, the trait of a trait item, the enum of a variant.
    pub owner: Option<Name>,
    /// The start of the name, in bytes.
    pub start: u32,
    /// The trait of an `impl Trait for Type` item.
    pub trait_name: Option<Name>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId(pub u32);

/// An `impl` block, found again with a parse of its file.
#[derive(Clone, Copy, Debug)]
pub struct ImplRef {
    pub file: FileId,
    /// The start of the `impl` item, in bytes.
    pub start: u32,
    pub trait_name: Option<Name>,
}

pub struct Index {
    /// The macros called without arguments at item level. A change to the file of the call or of
    /// the macro expands the macro again.
    calls: Vec<Call>,
    crate_by_root: HashMap<PathBuf, u32>,
    crates: Vec<CrateInfo>,
    /// True for a dependency: no occurrences, no items in blocks.
    declarations_only: bool,
    decls: HashMap<Name, Vec<Decl>>,
    file_by_path: HashMap<PathBuf, FileId>,
    files: Vec<FileInfo>,
    /// The expansion files of removed calls, used again by new calls.
    free_files: Vec<FileId>,
    impls: HashMap<Name, Vec<ImplRef>>,
    interner: Interner,
    modules: Vec<Module>,
    occurrences: HashMap<Name, Vec<(FileId, u32)>>,
}

impl Index {
    /// Indexes the files on a few threads. The merge runs on the caller thread.
    #[must_use]
    pub fn build(files: &[PathBuf], declarations_only: bool) -> Self {
        let mut index = Self::new(declarations_only);
        let threads = thread::available_parallelism().map_or(2, |n| return n.get().min(8));
        let chunk = files.len().div_ceil(threads).max(1);
        let summaries: Vec<Vec<Summary>> = thread::scope(|scope| {
            // All the threads start before the first `join`.
            let mut handles = Vec::with_capacity(threads);
            for part in files.chunks(chunk) {
                handles.push(scope.spawn(move || {
                    return part
                        .iter()
                        .filter_map(|path| return summarize_path(path, declarations_only))
                        .collect::<Vec<_>>();
                }));
            }
            return handles
                .into_iter()
                .filter_map(|handle| match handle.join() {
                    Err(_) => {
                        console::error(
                            "zed-lite-lsp: an indexing thread failed: its files are not indexed",
                        );
                        return None;
                    }
                    Ok(summaries) => return Some(summaries),
                })
                .collect();
        });
        for summary in summaries.into_iter().flatten() {
            index.add(summary);
        }
        index.expand_calls(|_, _| return true, &|path| {
            return fs::read_to_string(path).ok();
        });
        return index;
    }

    /// The crate of a module.
    #[must_use]
    pub fn crate_info(&self, module: ModId) -> Option<&CrateInfo> {
        let info = match self.module(module) {
            None => return None,
            Some(info) => info,
        };
        return self.crates.get(to_usize(info.crate_id));
    }

    /// The crate root module of each library crate, by name.
    #[must_use]
    pub fn crate_named(&self, name: &str) -> Option<ModId> {
        return self
            .crates
            .iter()
            .find(|info| return info.lib && info.name == name)
            .map(|info| return info.root);
    }

    pub fn decls_named(&self, name: &str) -> &[Decl] {
        return self
            .name(name)
            .and_then(|name| return self.decls.get(&name))
            .map_or(&[], Vec::as_slice);
    }

    #[must_use]
    pub fn file(&self, path: &Path) -> Option<FileId> {
        return self.file_by_path.get(path).copied();
    }

    #[must_use]
    pub fn file_path(&self, file: FileId) -> Option<&Path> {
        return self
            .files
            .get(to_usize(file.0))
            .map(|info| return info.path.as_path());
    }

    pub fn impls_of(&self, type_name: &str) -> &[ImplRef] {
        return self
            .name(type_name)
            .and_then(|name| return self.impls.get(&name))
            .map_or(&[], Vec::as_slice);
    }

    /// The crate root module of the first library crate.
    #[must_use]
    pub fn library(&self) -> Option<ModId> {
        return self
            .crates
            .iter()
            .find(|info| return info.lib)
            .map(|info| return info.root);
    }

    #[must_use]
    pub fn module(&self, id: ModId) -> Option<&Module> {
        return self.modules.get(to_usize(id.0));
    }

    /// The file of a module that is a file, not an inline `mod m { … }`.
    #[must_use]
    pub fn module_file(&self, module: ModId) -> Option<FileId> {
        let position = match self
            .files
            .iter()
            .position(|info| return info.module == module && !info.expansion && !info.removed)
        {
            None => return None,
            Some(position) => position,
        };
        return u32::try_from(position).ok().map(FileId);
    }

    #[must_use]
    pub fn module_of(&self, file: FileId) -> Option<ModId> {
        return self
            .files
            .get(to_usize(file.0))
            .map(|info| return info.module);
    }

    #[must_use]
    pub fn name(&self, text: &str) -> Option<Name> {
        return self.interner.ids.get(text).copied();
    }

    pub fn occurrences(&self, name: &str) -> &[(FileId, u32)] {
        return self
            .name(name)
            .and_then(|name| return self.occurrences.get(&name))
            .map_or(&[], Vec::as_slice);
    }

    /// Removes a file that is gone. `texts` gives the text of the other files.
    pub fn remove_file(&mut self, path: &Path, texts: &Texts<'_>) {
        // The path keeps its id: the file can come back, with the same id.
        let file = match self.file(path) {
            None => return,
            Some(file) => file,
        };
        let macros = self.macros_of(file);
        self.forget(file);
        self.drop_calls(file);
        match self.files.get_mut(to_usize(file.0)) {
            None => {}
            Some(info) => {
                info.removed = true;
            }
        }
        self.expand_calls(
            |_, call| return call.source == Some(file) || macros.contains(&call.name),
            texts,
        );
    }

    pub fn stats(&self) -> Stats {
        return Stats {
            declarations: self.decls.values().map(Vec::len).sum(),
            files: self.files.len(),
            names: self.interner.names.len(),
            occurrences: self.occurrences.values().map(Vec::len).sum(),
        };
    }

    #[must_use]
    pub fn text(&self, name: Name) -> &str {
        return self
            .interner
            .names
            .get(to_usize(name.0))
            .map_or("", |text| return text);
    }

    /// Indexes a file again, with its new text. `texts` gives the text of the other files: the
    /// open documents first.
    pub fn update_file(&mut self, path: &Path, text: String, texts: &Texts<'_>) {
        let mut macros = Vec::new();
        match self.file(path) {
            None => {}
            Some(file) => {
                macros = self.macros_of(file);
                self.forget(file);
                self.drop_calls(file);
            }
        }
        let first_new = self.calls.len();
        match summarize(path.to_path_buf(), text, self.declarations_only) {
            None => {}
            Some(summary) => {
                self.add(summary);
            }
        }
        let file = match self.file(path) {
            None => return,
            Some(file) => file,
        };
        macros.extend(self.macros_of(file));
        // Only the calls of this file, and the calls of a macro of this file, change.
        self.expand_calls(
            |at, call| {
                return at >= first_new || call.source == Some(file) || macros.contains(&call.name);
            },
            texts,
        );
    }

    fn add(&mut self, summary: Summary) {
        let module = self.file_module(&summary.layout);
        let file = self.file_id(&summary.path, module);
        let mut names = Vec::new();
        self.add_items(file, module, summary.items, &mut names);
        for call in summary.calls {
            let call_module = self.child_path(module, &call.modules);
            let name = self.interner.intern(&call.name);
            let expansion = self.expansion_file(call_module);
            self.calls.push(Call {
                caller: file,
                expansion,
                module: call_module,
                name,
                source: None,
            });
        }
        for (start, end) in summary.occurrences {
            let text = summary
                .text
                .get(to_usize(start)..to_usize(end))
                .unwrap_or("");
            let name = self.interner.intern(text);
            self.occurrences
                .entry(name)
                .or_default()
                .push((file, start));
            names.push(name);
        }
        self.set_names(file, names);
    }

    /// Adds the declarations, the impls and the `use` items of a file to a module.
    fn add_items(&mut self, file: FileId, module: ModId, items: Items, names: &mut Vec<Name>) {
        for raw in items.decls {
            let decl_module = self.child_path(module, &raw.modules);
            let name = self.interner.intern(&raw.name);
            if raw.kind == Kind::Mod {
                self.child(decl_module, name);
            }
            let decl = Decl {
                end: raw.end,
                file,
                in_block: raw.in_block,
                kind: raw.kind,
                module: decl_module,
                name,
                owner: raw.owner.map(|owner| return self.interner.intern(&owner)),
                start: raw.start,
                trait_name: raw
                    .trait_name
                    .map(|trait_name| return self.interner.intern(&trait_name)),
            };
            self.decls.entry(name).or_default().push(decl);
            names.push(name);
        }
        for raw in items.impls {
            let name = self.interner.intern(&raw.type_name);
            let trait_name = raw
                .trait_name
                .map(|trait_name| return self.interner.intern(&trait_name));
            self.impls.entry(name).or_default().push(ImplRef {
                file,
                start: raw.start,
                trait_name,
            });
            names.push(name);
        }
        for raw in items.uses {
            let use_module = self.child_path(module, &raw.modules);
            let entry = Use {
                alias: raw.alias.map(|alias| return self.interner.intern(&alias)),
                file,
                path: raw
                    .path
                    .iter()
                    .map(|segment| return self.interner.intern(segment))
                    .collect(),
            };
            match self.modules.get_mut(to_usize(use_module.0)) {
                None => {}
                Some(target) => {
                    target.uses.push(entry);
                }
            }
            match self.files.get_mut(to_usize(file.0)) {
                None => {}
                Some(info) => {
                    info.use_modules.push(use_module);
                }
            }
        }
    }

    /// The child module with this name, created when it is missing.
    fn child(&mut self, parent: ModId, name: Name) -> ModId {
        let found = self.module(parent).and_then(|module| {
            return module.children.iter().copied().find(|child| {
                return self
                    .module(*child)
                    .is_some_and(|info| return info.name == name);
            });
        });
        match found {
            None => {}
            Some(found) => return found,
        }
        let crate_id = self
            .module(parent)
            .map_or(0, |module| return module.crate_id);
        let id = self.push_module(name, Some(parent), crate_id);
        match self.modules.get_mut(to_usize(parent.0)) {
            None => {}
            Some(module) => {
                module.children.push(id);
            }
        }
        return id;
    }

    fn child_path(&mut self, mut module: ModId, names: &[String]) -> ModId {
        for name in names {
            let name = self.interner.intern(name);
            module = self.child(module, name);
        }
        return module;
    }

    /// The root module of the crate of a file. It creates the crate on first use.
    fn crate_root(&mut self, layout: &Layout) -> ModId {
        match self
            .crate_by_root
            .get(&layout.crate_root)
            .and_then(|id| return self.crates.get(to_usize(*id)))
        {
            None => {}
            Some(info) => return info.root,
        }
        let crate_id = to_u32(self.crates.len());
        let name = self.interner.intern(&layout.crate_name);
        let root = self.push_module(name, None, crate_id);
        self.crates.push(CrateInfo {
            lib: layout.lib,
            name: layout.crate_name.clone(),
            package: layout::package_dir(&layout.crate_root),
            root,
        });
        self.crate_by_root
            .insert(layout.crate_root.clone(), crate_id);
        return root;
    }

    /// Removes the calls of a file and their expansions.
    fn drop_calls(&mut self, caller: FileId) {
        let (dropped, kept): (Vec<Call>, Vec<Call>) = mem::take(&mut self.calls)
            .into_iter()
            .partition(|call| return call.caller == caller);
        self.calls = kept;
        for call in dropped {
            self.forget(call.expansion);
            self.free_files.push(call.expansion);
        }
    }

    /// Indexes the body of each macro that a module calls without arguments: serde defines its
    /// items in `macro_rules! crate_root`, then calls `crate_root!();`.
    fn expand_calls(&mut self, which: impl Fn(usize, &Call) -> bool, texts: &Texts<'_>) {
        for at in 0..self.calls.len() {
            let call = match self.calls.get(at).copied() {
                None => break,
                Some(call) => call,
            };
            if !which(at, &call) {
                continue;
            }
            self.forget(call.expansion);
            self.set_source(at, None);
            let crate_id = self.module(call.module).map(|info| return info.crate_id);
            let macros: Vec<Decl> = self.decls.get(&call.name).map_or_default(|decls| {
                return decls
                    .iter()
                    .copied()
                    .filter(|decl| {
                        return decl.kind == Kind::Macro
                            && self.module(decl.module).map(|info| return info.crate_id)
                                == crate_id;
                    })
                    .collect();
            });
            // A macro of the same file wins: serde has a second `crate_root` for docs.rs.
            let found = macros
                .iter()
                .find(|decl| return decl.file == call.caller)
                .or_else(|| return macros.first())
                .copied();
            let decl = match found {
                None => continue,
                Some(decl) => decl,
            };
            let path = match self.file_path(decl.file).map(Path::to_path_buf) {
                None => continue,
                Some(path) => path,
            };
            // The text of the open document: the offsets of the macro come from it.
            let items = texts(&path).and_then(|text| return macro_items(&text, decl.start));
            let items = match items {
                None => continue,
                Some(items) => items,
            };
            match self.files.get_mut(to_usize(call.expansion.0)) {
                None => {}
                Some(info) => {
                    info.path = path;
                }
            }
            self.set_source(at, Some(decl.file));
            let mut names = Vec::new();
            self.add_items(call.expansion, call.module, items, &mut names);
            self.set_names(call.expansion, names);
        }
    }

    /// A file for the items of one expansion. A free one is used again.
    fn expansion_file(&mut self, module: ModId) -> FileId {
        match self.free_files.pop() {
            None => {}
            Some(file) => {
                match self.files.get_mut(to_usize(file.0)) {
                    None => {}
                    Some(info) => {
                        info.module = module;
                    }
                }
                return file;
            }
        }
        let file = FileId(to_u32(self.files.len()));
        self.files.push(FileInfo {
            expansion: true,
            module,
            names: Vec::new(),
            path: PathBuf::new(),
            removed: false,
            use_modules: Vec::new(),
        });
        return file;
    }

    fn file_id(&mut self, path: &Path, module: ModId) -> FileId {
        match self.file(path) {
            None => {}
            Some(file) => {
                match self.files.get_mut(to_usize(file.0)) {
                    None => {}
                    Some(info) => {
                        info.module = module;
                        info.removed = false;
                    }
                }
                return file;
            }
        }
        let file = FileId(to_u32(self.files.len()));
        self.files.push(FileInfo {
            expansion: false,
            module,
            names: Vec::new(),
            path: path.to_path_buf(),
            removed: false,
            use_modules: Vec::new(),
        });
        self.file_by_path.insert(path.to_path_buf(), file);
        return file;
    }

    /// The module of a file, from its layout. It creates the crate and the modules.
    fn file_module(&mut self, layout: &Layout) -> ModId {
        let root = self.crate_root(layout);
        return self.child_path(root, &layout.module_path);
    }

    /// Removes the entries of a file. Its modules stay: another file can use them.
    fn forget(&mut self, file: FileId) {
        let names = match self.files.get_mut(to_usize(file.0)) {
            None => return,
            Some(info) => mem::take(&mut info.names),
        };
        for name in names {
            match self.decls.get_mut(&name) {
                None => {}
                Some(decls) => {
                    decls.retain(|decl| return decl.file != file);
                }
            }
            match self.impls.get_mut(&name) {
                None => {}
                Some(impls) => {
                    impls.retain(|item| return item.file != file);
                }
            }
            match self.occurrences.get_mut(&name) {
                None => {}
                Some(occurrences) => {
                    occurrences.retain(|(other, _)| return *other != file);
                }
            }
        }
        let modules = self
            .files
            .get_mut(to_usize(file.0))
            .map_or_default(|info| return mem::take(&mut info.use_modules));
        for module in modules {
            match self.modules.get_mut(to_usize(module.0)) {
                None => {}
                Some(module) => {
                    module.uses.retain(|entry| return entry.file != file);
                }
            }
        }
    }

    /// The names of the macros that a file declares.
    fn macros_of(&self, file: FileId) -> Vec<Name> {
        let names = self
            .files
            .get(to_usize(file.0))
            .map_or(&[][..], |info| return &info.names);
        return names
            .iter()
            .copied()
            .filter(|name| {
                return self.decls.get(name).is_some_and(|decls| {
                    return decls
                        .iter()
                        .any(|decl| return decl.kind == Kind::Macro && decl.file == file);
                });
            })
            .collect();
    }

    fn new(declarations_only: bool) -> Self {
        return Self {
            calls: Vec::new(),
            crate_by_root: HashMap::new(),
            crates: Vec::new(),
            decls: HashMap::new(),
            declarations_only,
            file_by_path: HashMap::new(),
            files: Vec::new(),
            free_files: Vec::new(),
            impls: HashMap::new(),
            interner: Interner::default(),
            modules: Vec::new(),
            occurrences: HashMap::new(),
        };
    }

    fn push_module(&mut self, name: Name, parent: Option<ModId>, crate_id: u32) -> ModId {
        let id = ModId(to_u32(self.modules.len()));
        self.modules.push(Module {
            children: Vec::new(),
            crate_id,
            name,
            parent,
            uses: Vec::new(),
        });
        return id;
    }

    fn set_names(&mut self, file: FileId, mut names: Vec<Name>) {
        names.sort_unstable_by_key(|name| return name.0);
        names.dedup();
        match self.files.get_mut(to_usize(file.0)) {
            None => {}
            Some(info) => {
                info.names = names;
            }
        }
    }

    /// Keeps the file of the macro that a call expanded.
    fn set_source(&mut self, at: usize, source: Option<FileId>) {
        match self.calls.get_mut(at) {
            None => {}
            Some(call) => {
                call.source = source;
            }
        }
    }
}

/// The kind of a declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Const,
    Enum,
    Field,
    Fn,
    Macro,
    /// A function in an `impl` block or in a trait.
    Method,
    Mod,
    Static,
    Struct,
    Trait,
    TypeAlias,
    Union,
    Variant,
}

impl Kind {
    /// True for the declarations that a module holds, and a path can name.
    #[must_use]
    pub const fn is_item(self) -> bool {
        return !matches!(self, Self::Field | Self::Method | Self::Variant);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModId(pub u32);

#[derive(Debug)]
pub struct Module {
    pub children: Vec<ModId>,
    pub crate_id: u32,
    pub name: Name,
    pub parent: Option<ModId>,
    pub uses: Vec<Use>,
}

/// An interned name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Name(pub u32);

/// Index sizes, for the measurement of memory.
#[derive(Debug, Default)]
pub struct Stats {
    pub declarations: usize,
    pub files: usize,
    pub names: usize,
    pub occurrences: usize,
}

/// One name that a `use` item brings into a module: `use a::b as c` or `use a::*`.
#[derive(Clone, Debug)]
pub struct Use {
    /// The name in the module. `None` for a glob.
    pub alias: Option<Name>,
    pub file: FileId,
    pub path: Box<[Name]>,
}

/// A call to a macro without arguments, at item level.
#[derive(Clone, Copy)]
struct Call {
    caller: FileId,
    /// The file that holds the items of the expansion.
    expansion: FileId,
    module: ModId,
    name: Name,
    /// The file of the macro of the last expansion.
    source: Option<FileId>,
}

/// The state of the walk that collects the declarations of a file.
struct Collect<'text> {
    /// True when the walk goes into the function bodies and the values of the constants.
    blocks: bool,
    calls: Vec<RawCall>,
    decls: Vec<RawDecl>,
    impls: Vec<RawImpl>,
    /// True in a function body or in the value of a constant.
    in_block: bool,
    /// The inline modules around the node.
    modules: Vec<String>,
    owner: Option<String>,
    /// The offset of `text` in the file: a macro body is parsed alone.
    shift: u32,
    text: &'text str,
    trait_name: Option<String>,
    uses: Vec<RawUse>,
}

impl Collect<'_> {
    fn push(
        &mut self,
        name: Node<'_>,
        kind: Kind,
        owner: Option<String>,
        trait_name: Option<String>,
    ) {
        self.decls.push(RawDecl {
            end: to_u32(name.end_byte()).saturating_add(self.shift),
            in_block: self.in_block,
            kind,
            modules: self.modules.clone(),
            name: self.text.get(name.byte_range()).unwrap_or("").to_owned(),
            owner,
            start: to_u32(name.start_byte()).saturating_add(self.shift),
            trait_name,
        });
    }
}

#[derive(Debug)]
struct FileInfo {
    /// True for the items of a macro expansion: their places are in the file of the macro.
    expansion: bool,
    module: ModId,
    /// The names of the file: the index removes them when the file changes.
    names: Vec<Name>,
    path: PathBuf,
    /// True for a file that is gone from the disk.
    removed: bool,
    /// The modules that hold the `use` items of the file.
    use_modules: Vec<ModId>,
}

#[derive(Default)]
struct Interner {
    ids: HashMap<Box<str>, Name>,
    names: Vec<Box<str>>,
}

impl Interner {
    fn intern(&mut self, text: &str) -> Name {
        match self.ids.get(text) {
            None => {}
            Some(name) => return *name,
        }
        let name = Name(to_u32(self.names.len()));
        self.names.push(text.into());
        self.ids.insert(text.into(), name);
        return name;
    }
}

/// The declarations, impls and `use` items of a file or of a macro body.
#[derive(Default)]
struct Items {
    decls: Vec<RawDecl>,
    impls: Vec<RawImpl>,
    uses: Vec<RawUse>,
}

struct RawCall {
    modules: Vec<String>,
    name: String,
}

struct RawDecl {
    end: u32,
    in_block: bool,
    kind: Kind,
    modules: Vec<String>,
    name: String,
    owner: Option<String>,
    start: u32,
    trait_name: Option<String>,
}

struct RawImpl {
    start: u32,
    trait_name: Option<String>,
    type_name: String,
}

struct RawUse {
    alias: Option<String>,
    modules: Vec<String>,
    path: Vec<String>,
}

/// What a parse of one file gives to the index.
struct Summary {
    /// The macros that the file calls without arguments, at item level.
    calls: Vec<RawCall>,
    items: Items,
    layout: Layout,
    occurrences: Vec<(u32, u32)>,
    path: PathBuf,
    text: String,
}

/// The parts of a `use` tree, each with its full path.
pub fn flatten_use(
    node: Node<'_>,
    text: &str,
    prefix: &[String],
    out: &mut Vec<(Option<String>, Vec<String>)>,
) {
    match node.kind() {
        "crate" | "identifier" | "scoped_identifier" | "self" | "super" => {
            let mut path = prefix.to_vec();
            path.extend(segments(node, text));
            strip_self(&mut path);
            let alias = path.last().cloned();
            out.push((alias, path));
        }
        "scoped_use_list" => {
            let mut inner = prefix.to_vec();
            match node.child_by_field_name("path") {
                None => {}
                Some(path) => {
                    inner.extend(segments(path, text));
                }
            }
            match node.child_by_field_name("list") {
                None => {}
                Some(list) => {
                    flatten_use(list, text, &inner, out);
                }
            }
        }
        "use_as_clause" => {
            let mut path = prefix.to_vec();
            match node.child_by_field_name("path") {
                None => {}
                Some(inner) => {
                    path.extend(segments(inner, text));
                }
            }
            strip_self(&mut path);
            let alias = node
                .child_by_field_name("alias")
                .and_then(|alias| return text.get(alias.byte_range()));
            out.push((alias.map(str::to_owned), path));
        }
        "use_list" => {
            for child in parse::children(node) {
                flatten_use(child, text, prefix, out);
            }
        }
        "use_wildcard" => {
            let mut path = prefix.to_vec();
            match parse::children(node).first() {
                None => {}
                Some(inner) => {
                    path.extend(segments(*inner, text));
                }
            }
            out.push((None, path));
        }
        _ => {}
    }
}

/// The `.rs` files of a folder. It skips the files that git ignores, and `target`.
pub fn rust_files(dir: &Path) -> Vec<PathBuf> {
    return ignore::WalkBuilder::new(dir)
        .filter_entry(|entry| return entry.file_name() != "target")
        .build()
        .flatten()
        .filter(|entry| {
            return entry
                .path()
                .extension()
                .is_some_and(|ext| return ext == "rs");
        })
        .filter(|entry| {
            return entry
                .metadata()
                .is_ok_and(|metadata| return metadata.is_file());
        })
        .map(ignore::DirEntry::into_path)
        .collect();
}

/// The segments of a path node: `a::b::c` gives `a`, `b`, `c`.
#[must_use]
pub fn segments(node: Node<'_>, text: &str) -> Vec<String> {
    match node.kind() {
        "generic_type" => {
            return node
                .child_by_field_name("type")
                .map_or_default(|inner| return segments(inner, text));
        }
        "scoped_identifier" | "scoped_type_identifier" => {
            let mut result = node
                .child_by_field_name("path")
                .map_or_default(|path| return segments(path, text));
            match node.child_by_field_name("name") {
                None => {}
                Some(name) => {
                    result.push(text.get(name.byte_range()).unwrap_or("").to_owned());
                }
            }
            return result;
        }
        _ => return vec![text.get(node.byte_range()).unwrap_or("").to_owned()],
    }
}

/// The outermost items under a node. The walk has no recursion: an expression can be very deep.
fn block_items(node: Node<'_>) -> Vec<Node<'_>> {
    let mut found = Vec::new();
    let mut cursor = node.walk();
    loop {
        let current = cursor.node();
        let is_item = BLOCK_ITEMS.contains(&current.kind());
        if is_item {
            found.push(current);
        }
        // An inline module is not walked: its names would go into the module of the file.
        let is_leaf = is_item || current.kind() == "mod_item";
        if (!is_leaf && cursor.goto_first_child()) || cursor.goto_next_sibling() {
            continue;
        }
        loop {
            if !cursor.goto_parent() {
                return found;
            }
            if cursor.goto_next_sibling() {
                break;
            }
        }
    }
}

/// Collects the declarations of a node and of its children.
fn collect(node: Node<'_>, ctx: &mut Collect<'_>) {
    for child in parse::children(node) {
        collect_item(child, ctx);
    }
}

/// Collects the items in the blocks of a function body or of the value of a constant.
fn collect_block(body: Option<Node<'_>>, ctx: &mut Collect<'_>) {
    let body = match body {
        Some(body) if ctx.blocks => body,
        Some(_) | None => return,
    };
    let saved = (ctx.in_block, ctx.owner.take(), ctx.trait_name.take());
    ctx.in_block = true;
    for item in block_items(body) {
        collect_item(item, ctx);
    }
    (ctx.in_block, ctx.owner, ctx.trait_name) = saved;
}

fn collect_fields(node: Node<'_>, owner: &str, ctx: &mut Collect<'_>) {
    let body = match node.child_by_field_name("body") {
        None => return,
        Some(body) => body,
    };
    for field in parse::children(body) {
        if field.kind() != "field_declaration" {
            continue;
        }
        match field.child_by_field_name("name") {
            None => {}
            Some(name) => {
                ctx.push(name, Kind::Field, Some(owner.to_owned()), None);
            }
        }
    }
}

fn collect_impl(node: Node<'_>, ctx: &mut Collect<'_>) {
    let type_name = node
        .child_by_field_name("type")
        .and_then(|item| return parse::type_name(item, ctx.text))
        .map(str::to_owned);
    let trait_name = node
        .child_by_field_name("trait")
        .and_then(|item| return parse::type_name(item, ctx.text))
        .map(str::to_owned);
    match &type_name {
        None => {}
        Some(type_name) => {
            ctx.impls.push(RawImpl {
                start: to_u32(node.start_byte()).saturating_add(ctx.shift),
                trait_name: trait_name.clone(),
                type_name: type_name.clone(),
            });
        }
    }
    match node.child_by_field_name("body") {
        None => {}
        Some(body) => {
            let saved = (
                mem::replace(&mut ctx.owner, type_name),
                mem::replace(&mut ctx.trait_name, trait_name),
            );
            collect(body, ctx);
            (ctx.owner, ctx.trait_name) = saved;
        }
    }
}

fn collect_item(node: Node<'_>, ctx: &mut Collect<'_>) {
    let kind = match node.kind() {
        "associated_type" | "type_item" => Kind::TypeAlias,
        "const_item" => Kind::Const,
        "enum_item" => Kind::Enum,
        "expression_statement" | "macro_invocation" if ctx.in_block => return,
        "expression_statement" => {
            // `name!();` at item level is a statement for tree-sitter.
            let call = parse::children(node)
                .into_iter()
                .find(|child| return child.kind() == "macro_invocation");
            match call {
                None => {}
                Some(call) => {
                    collect_macro_body(call, ctx);
                }
            }
            return;
        }
        "foreign_mod_item" => {
            match node.child_by_field_name("body") {
                None => {}
                Some(body) => {
                    collect(body, ctx);
                }
            }
            return;
        }
        "function_item" | "function_signature_item" if ctx.owner.is_some() => Kind::Method,
        "function_item" | "function_signature_item" => Kind::Fn,
        "impl_item" => {
            collect_impl(node, ctx);
            return;
        }
        "macro_definition" => Kind::Macro,
        "macro_invocation" => {
            collect_macro_body(node, ctx);
            return;
        }
        "mod_item" => Kind::Mod,
        "static_item" => Kind::Static,
        "struct_item" => Kind::Struct,
        "trait_item" => Kind::Trait,
        "union_item" => Kind::Union,
        "use_declaration" => {
            match node.child_by_field_name("argument") {
                None => {}
                Some(argument) => {
                    let mut parts = Vec::new();
                    flatten_use(argument, ctx.text, &[], &mut parts);
                    for (alias, path) in parts {
                        ctx.uses.push(RawUse {
                            alias,
                            modules: ctx.modules.clone(),
                            path,
                        });
                    }
                }
            }
            return;
        }
        _ => return,
    };
    let name = match node.child_by_field_name("name") {
        None => return,
        Some(name) => name,
    };
    let name_text = ctx.text.get(name.byte_range()).unwrap_or("").to_owned();
    ctx.push(name, kind, ctx.owner.clone(), ctx.trait_name.clone());
    match kind {
        Kind::Const | Kind::Static => collect_block(node.child_by_field_name("value"), ctx),
        Kind::Enum => collect_variants(node, &name_text, ctx),
        Kind::Field | Kind::Macro | Kind::TypeAlias | Kind::Variant => {}
        Kind::Fn | Kind::Method => collect_block(node.child_by_field_name("body"), ctx),
        Kind::Mod => match node.child_by_field_name("body") {
            None => {}
            Some(body) => {
                ctx.modules.push(name_text);
                collect(body, ctx);
                ctx.modules.pop();
            }
        },
        Kind::Struct | Kind::Union => collect_fields(node, &name_text, ctx),
        Kind::Trait => match node.child_by_field_name("body") {
            None => {}
            Some(body) => {
                let saved = (ctx.owner.replace(name_text), ctx.trait_name.take());
                collect(body, ctx);
                (ctx.owner, ctx.trait_name) = saved;
            }
        },
    }
}

/// The items in the body of a macro call at item level, such as `cfg_sync! { … }` of tokio.
/// The body is parsed alone, as a list of items.
fn collect_macro_body(node: Node<'_>, ctx: &mut Collect<'_>) {
    let tree_node = match parse::children(node)
        .into_iter()
        .find(|child| return child.kind() == "token_tree")
    {
        None => return,
        Some(tree_node) => tree_node,
    };
    let start = tree_node.start_byte().saturating_add(1);
    let end = tree_node.end_byte().saturating_sub(1);
    let body = match ctx.text.get(start..end) {
        None => return,
        Some(body) => body,
    };
    if body.trim().is_empty() {
        let name = node
            .child_by_field_name("macro")
            .filter(|name| return name.kind() == "identifier");
        match name.and_then(|name| return ctx.text.get(name.byte_range())) {
            None => {}
            Some(name) => {
                ctx.calls.push(RawCall {
                    modules: ctx.modules.clone(),
                    name: name.to_owned(),
                });
            }
        }
        return;
    }
    let tree = match parse::parse(body) {
        None => return,
        Some(tree) => tree,
    };
    let mut inner = Collect {
        blocks: false,
        calls: Vec::new(),
        decls: Vec::new(),
        impls: Vec::new(),
        in_block: false,
        modules: ctx.modules.clone(),
        owner: ctx.owner.clone(),
        shift: ctx.shift.saturating_add(to_u32(start)),
        text: body,
        trait_name: ctx.trait_name.clone(),
        uses: Vec::new(),
    };
    collect(tree.root_node(), &mut inner);
    let known: Vec<u32> = inner.decls.iter().map(|decl| return decl.start).collect();
    for (keyword, name) in keyword_names(tree_node) {
        let name_start = to_u32(name.start_byte()).saturating_add(ctx.shift);
        if !known.contains(&name_start) {
            ctx.push(name, keyword, ctx.owner.clone(), None);
        }
    }
    ctx.calls.append(&mut inner.calls);
    ctx.decls.append(&mut inner.decls);
    ctx.impls.append(&mut inner.impls);
    ctx.uses.append(&mut inner.uses);
}

/// Every identifier of the tree, as byte ranges.
fn collect_occurrences(node: Node<'_>, out: &mut Vec<(u32, u32)>) {
    let mut cursor = node.walk();
    loop {
        let current = cursor.node();
        if parse::is_identifier(current.kind()) {
            out.push((to_u32(current.start_byte()), to_u32(current.end_byte())));
        }
        if cursor.goto_first_child() || cursor.goto_next_sibling() {
            continue;
        }
        loop {
            if !cursor.goto_parent() {
                return;
            }
            if cursor.goto_next_sibling() {
                break;
            }
        }
    }
}

fn collect_variants(node: Node<'_>, owner: &str, ctx: &mut Collect<'_>) {
    let body = match node.child_by_field_name("body") {
        None => return,
        Some(body) => body,
    };
    for variant in parse::children(body) {
        let name = match variant.child_by_field_name("name") {
            None => continue,
            Some(name) => name,
        };
        ctx.push(name, Kind::Variant, Some(owner.to_owned()), None);
        let variant_name = ctx.text.get(name.byte_range()).unwrap_or("").to_owned();
        collect_fields(variant, &variant_name, ctx);
    }
}

/// The text of a file, for the names of its occurrences. A dependency has none.
fn kept_text(text: String, declarations_only: bool) -> String {
    if declarations_only {
        return String::new();
    }
    return text;
}

/// The names after an item keyword at the top of a macro body: `bitflags! { pub struct Mode:
/// u32 { … } }` is not Rust, but it declares `Mode`.
fn keyword_names(token_tree: Node<'_>) -> Vec<(Kind, Node<'_>)> {
    let mut cursor = token_tree.walk();
    let tokens: Vec<Node<'_>> = token_tree.children(&mut cursor).collect();
    return tokens
        .array_windows()
        .filter_map(|[keyword, name]| {
            let kind = match keyword.kind() {
                "const" => Kind::Const,
                "enum" => Kind::Enum,
                "fn" => Kind::Fn,
                "mod" => Kind::Mod,
                "static" => Kind::Static,
                "struct" => Kind::Struct,
                "trait" => Kind::Trait,
                "type" => Kind::TypeAlias,
                "union" => Kind::Union,
                _ => return None,
            };
            return (name.kind() == "identifier").then_some((kind, *name));
        })
        .collect();
}

/// The items of the first rule of the `macro_rules!` whose name starts at an offset.
fn macro_items(text: &str, name_start: u32) -> Option<Items> {
    let tree = match parse::parse(text) {
        None => return None,
        Some(tree) => tree,
    };
    let start = to_usize(name_start);
    let definition = match tree
        .root_node()
        .descendant_for_byte_range(start, start)
        .and_then(|name| return name.parent())
    {
        None => return None,
        Some(definition) => definition,
    };
    let rule = match parse::children(definition)
        .into_iter()
        .find(|child| return child.kind() == "macro_rule")
    {
        None => return None,
        Some(rule) => rule,
    };
    let body = match rule.child_by_field_name("right") {
        None => return None,
        Some(body) => body,
    };
    let inner_start = body.start_byte().saturating_add(1);
    let inner = match text.get(inner_start..body.end_byte().saturating_sub(1)) {
        None => return None,
        Some(inner) => inner,
    };
    let inner_tree = match parse::parse(inner) {
        None => return None,
        Some(inner_tree) => inner_tree,
    };
    let mut ctx = Collect {
        blocks: false,
        calls: Vec::new(),
        decls: Vec::new(),
        impls: Vec::new(),
        in_block: false,
        modules: Vec::new(),
        owner: None,
        shift: to_u32(inner_start),
        text: inner,
        trait_name: None,
        uses: Vec::new(),
    };
    collect(inner_tree.root_node(), &mut ctx);
    return Some(Items {
        decls: ctx.decls,
        impls: ctx.impls,
        uses: ctx.uses,
    });
}

/// `use a::{self}` names `a`: the `self` segment goes away.
fn strip_self(path: &mut Vec<String>) {
    if path.len() > 1 && path.last().is_some_and(|last| return last == "self") {
        path.pop();
    }
}

fn summarize(path: PathBuf, text: String, declarations_only: bool) -> Option<Summary> {
    let tree = match parse::parse(&text) {
        None => return None,
        Some(tree) => tree,
    };
    let mut ctx = Collect {
        blocks: !declarations_only,
        calls: Vec::new(),
        decls: Vec::new(),
        impls: Vec::new(),
        in_block: false,
        modules: Vec::new(),
        owner: None,
        shift: 0,
        text: &text,
        trait_name: None,
        uses: Vec::new(),
    };
    collect(tree.root_node(), &mut ctx);
    let calls = ctx.calls;
    let items = Items {
        decls: ctx.decls,
        impls: ctx.impls,
        uses: ctx.uses,
    };
    let mut occurrences = Vec::new();
    if !declarations_only {
        collect_occurrences(tree.root_node(), &mut occurrences);
    }
    let layout = layout::layout(&path);
    return Some(Summary {
        calls,
        items,
        layout,
        occurrences,
        path,
        text: kept_text(text, declarations_only),
    });
}

fn summarize_path(path: &Path, declarations_only: bool) -> Option<Summary> {
    let text = match fs::read_to_string(path).ok() {
        None => return None,
        Some(text) => text,
    };
    return summarize(path.to_path_buf(), text, declarations_only);
}
