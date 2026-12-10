//! The permanent index of names of one root, or of one dependency.
//!
//! It keeps the declarations, the `use` items, the `impl` blocks and, for a root, each
//! identifier. It keeps no syntax tree: a request parses the files again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::thread;

use tree_sitter::Node;

use crate::layout::{self, Layout};
use crate::parse;

/// The text of a file: the open document, or the file on disk.
pub type Texts<'a> = dyn Fn(&Path) -> Option<String> + 'a;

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

#[derive(Debug)]
pub struct FileInfo {
    /// True for the items of a macro expansion: their places are in the file of the macro.
    pub expansion: bool,
    pub module: ModId,
    /// The names of the file: the index removes them when the file changes.
    names: Vec<Name>,
    pub path: PathBuf,
    /// True for a file that is gone from the disk.
    pub removed: bool,
    /// The modules that hold the `use` items of the file.
    use_modules: Vec<ModId>,
}

/// An `impl` block, found again with a parse of its file.
#[derive(Clone, Copy, Debug)]
pub struct ImplRef {
    pub file: FileId,
    /// The start of the `impl` item, in bytes.
    pub start: u32,
    pub trait_name: Option<Name>,
}

pub struct Index {
    /// The macros called without arguments at item level. The index expands them again after
    /// each change.
    calls: Vec<Call>,
    crate_by_root: HashMap<PathBuf, u32>,
    pub crates: Vec<CrateInfo>,
    /// True for a dependency: no occurrences, no items in function bodies.
    declarations_only: bool,
    decls: HashMap<Name, Vec<Decl>>,
    file_by_path: HashMap<PathBuf, FileId>,
    pub files: Vec<FileInfo>,
    /// The expansion files of removed calls, used again by new calls.
    free_files: Vec<FileId>,
    impls: HashMap<Name, Vec<ImplRef>>,
    interner: Interner,
    pub modules: Vec<Module>,
    occurrences: HashMap<Name, Vec<(FileId, u32)>>,
}

impl Index {
    /// Indexes the files on a few threads. The merge runs on the caller thread.
    #[must_use]
    pub fn build(files: &[PathBuf], declarations_only: bool) -> Index {
        let mut index = Index::new(declarations_only);
        let threads = thread::available_parallelism().map_or(2, |n| n.get().min(8));
        let chunk = files.len().div_ceil(threads).max(1);
        let summaries: Vec<Vec<Summary>> = thread::scope(|scope| {
            let handles: Vec<_> = files
                .chunks(chunk)
                .map(|part| {
                    scope.spawn(move || {
                        part.iter()
                            .filter_map(|path| summarize_path(path, declarations_only))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|handle| handle.join().ok())
                .collect()
        });
        for summary in summaries.into_iter().flatten() {
            index.add(summary);
        }
        index.expand_calls(|_, _| true, &|path| std::fs::read_to_string(path).ok());
        index
    }

    /// The crate root module of each library crate, by name.
    #[must_use]
    pub fn crate_named(&self, name: &str) -> Option<ModId> {
        self.crates
            .iter()
            .find(|info| info.lib && info.name == name)
            .map(|info| info.root)
    }

    pub fn decls_named(&self, name: &str) -> &[Decl] {
        self.name(name)
            .and_then(|name| self.decls.get(&name))
            .map_or(&[], Vec::as_slice)
    }

    #[must_use]
    pub fn file(&self, path: &Path) -> Option<FileId> {
        self.file_by_path.get(path).copied()
    }

    #[must_use]
    pub fn file_path(&self, file: FileId) -> Option<&Path> {
        self.files
            .get(file.0 as usize)
            .map(|info| info.path.as_path())
    }

    pub fn impls_of(&self, type_name: &str) -> &[ImplRef] {
        self.name(type_name)
            .and_then(|name| self.impls.get(&name))
            .map_or(&[], Vec::as_slice)
    }

    #[must_use]
    pub fn module(&self, id: ModId) -> Option<&Module> {
        self.modules.get(id.0 as usize)
    }

    #[must_use]
    pub fn name(&self, text: &str) -> Option<Name> {
        self.interner.ids.get(text).copied()
    }

    pub fn occurrences(&self, name: &str) -> &[(FileId, u32)] {
        self.name(name)
            .and_then(|name| self.occurrences.get(&name))
            .map_or(&[], Vec::as_slice)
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
        if let Some(info) = self.files.get_mut(file.0 as usize) {
            info.removed = true;
        }
        self.expand_calls(
            |_, call| call.source == Some(file) || macros.contains(&call.name),
            texts,
        );
    }

    pub fn stats(&self) -> Stats {
        Stats {
            declarations: self.decls.values().map(Vec::len).sum(),
            files: self.files.len(),
            names: self.interner.names.len(),
            occurrences: self.occurrences.values().map(Vec::len).sum(),
        }
    }

    #[must_use]
    pub fn text(&self, name: Name) -> &str {
        self.interner
            .names
            .get(name.0 as usize)
            .map_or("", |text| text)
    }

    /// Indexes a file again, with its new text. `texts` gives the text of the other files: the
    /// open documents first.
    pub fn update_file(&mut self, path: &Path, text: String, texts: &Texts<'_>) {
        let mut macros = Vec::new();
        if let Some(file) = self.file(path) {
            macros = self.macros_of(file);
            self.forget(file);
            self.drop_calls(file);
        }
        let first_new = self.calls.len();
        if let Some(summary) = summarize(path.to_path_buf(), text, self.declarations_only) {
            self.add(summary);
        }
        let file = match self.file(path) {
            None => return,
            Some(file) => file,
        };
        macros.extend(self.macros_of(file));
        // Only the calls of this file, and the calls of a macro of this file, change.
        self.expand_calls(
            |at, call| at >= first_new || call.source == Some(file) || macros.contains(&call.name),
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
            let text = summary.text.get(start as usize..end as usize).unwrap_or("");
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
                kind: raw.kind,
                module: decl_module,
                name,
                owner: raw.owner.map(|owner| self.interner.intern(&owner)),
                start: raw.start,
                trait_name: raw.trait_name.map(|name| self.interner.intern(&name)),
            };
            self.decls.entry(name).or_default().push(decl);
            names.push(name);
        }
        for raw in items.impls {
            let name = self.interner.intern(&raw.type_name);
            let trait_name = raw.trait_name.map(|name| self.interner.intern(&name));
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
                alias: raw.alias.map(|alias| self.interner.intern(&alias)),
                file,
                path: raw
                    .path
                    .iter()
                    .map(|segment| self.interner.intern(segment))
                    .collect(),
            };
            if let Some(target) = self.modules.get_mut(use_module.0 as usize) {
                target.uses.push(entry);
            }
            if let Some(info) = self.files.get_mut(file.0 as usize) {
                info.use_modules.push(use_module);
            }
        }
    }

    /// The child module with this name, created when it is missing.
    fn child(&mut self, parent: ModId, name: Name) -> ModId {
        let found = self.module(parent).and_then(|module| {
            module
                .children
                .iter()
                .copied()
                .find(|child| self.module(*child).is_some_and(|m| m.name == name))
        });
        if let Some(found) = found {
            return found;
        }
        let crate_id = self.module(parent).map_or(0, |module| module.crate_id);
        let id = self.push_module(name, Some(parent), crate_id);
        if let Some(module) = self.modules.get_mut(parent.0 as usize) {
            module.children.push(id);
        }
        id
    }

    fn child_path(&mut self, mut module: ModId, names: &[String]) -> ModId {
        for name in names {
            let name = self.interner.intern(name);
            module = self.child(module, name);
        }
        module
    }

    /// The root module of the crate of a file. It creates the crate on first use.
    fn crate_root(&mut self, layout: &Layout) -> ModId {
        if let Some(info) = self
            .crate_by_root
            .get(&layout.crate_root)
            .and_then(|id| self.crates.get(*id as usize))
        {
            return info.root;
        }
        let crate_id = u32::try_from(self.crates.len()).unwrap_or(u32::MAX);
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
        root
    }

    /// Removes the calls of a file and their expansions.
    fn drop_calls(&mut self, caller: FileId) {
        let (dropped, kept): (Vec<Call>, Vec<Call>) = std::mem::take(&mut self.calls)
            .into_iter()
            .partition(|call| call.caller == caller);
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
            let call = self.calls[at];
            if !which(at, &call) {
                continue;
            }
            self.forget(call.expansion);
            self.calls[at].source = None;
            let crate_id = self.module(call.module).map(|info| info.crate_id);
            let macros: Vec<Decl> = self.decls.get(&call.name).map_or_default(|decls| {
                decls
                    .iter()
                    .copied()
                    .filter(|decl| {
                        decl.kind == Kind::Macro
                            && self.module(decl.module).map(|info| info.crate_id) == crate_id
                    })
                    .collect()
            });
            // A macro of the same file wins: serde has a second `crate_root` for docs.rs.
            let found = macros
                .iter()
                .find(|decl| decl.file == call.caller)
                .or_else(|| macros.first())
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
            let items = texts(&path).and_then(|text| macro_items(&text, decl.start));
            let items = match items {
                None => continue,
                Some(items) => items,
            };
            if let Some(info) = self.files.get_mut(call.expansion.0 as usize) {
                info.path = path;
            }
            self.calls[at].source = Some(decl.file);
            let mut names = Vec::new();
            self.add_items(call.expansion, call.module, items, &mut names);
            self.set_names(call.expansion, names);
        }
    }

    /// A file for the items of one expansion. A free one is used again.
    fn expansion_file(&mut self, module: ModId) -> FileId {
        if let Some(file) = self.free_files.pop() {
            if let Some(info) = self.files.get_mut(file.0 as usize) {
                info.module = module;
            }
            return file;
        }
        let file = FileId(u32::try_from(self.files.len()).unwrap_or(u32::MAX));
        self.files.push(FileInfo {
            expansion: true,
            module,
            names: Vec::new(),
            path: PathBuf::new(),
            removed: false,
            use_modules: Vec::new(),
        });
        file
    }

    fn file_id(&mut self, path: &Path, module: ModId) -> FileId {
        if let Some(file) = self.file(path) {
            if let Some(info) = self.files.get_mut(file.0 as usize) {
                info.module = module;
                info.removed = false;
            }
            return file;
        }
        let file = FileId(u32::try_from(self.files.len()).unwrap_or(u32::MAX));
        self.files.push(FileInfo {
            expansion: false,
            module,
            names: Vec::new(),
            path: path.to_path_buf(),
            removed: false,
            use_modules: Vec::new(),
        });
        self.file_by_path.insert(path.to_path_buf(), file);
        file
    }

    /// The module of a file, from its layout. It creates the crate and the modules.
    fn file_module(&mut self, layout: &Layout) -> ModId {
        let root = self.crate_root(layout);
        self.child_path(root, &layout.module_path)
    }

    /// Removes the entries of a file. Its modules stay: another file can use them.
    fn forget(&mut self, file: FileId) {
        let names = match self.files.get_mut(file.0 as usize) {
            None => return,
            Some(info) => std::mem::take(&mut info.names),
        };
        for name in names {
            if let Some(decls) = self.decls.get_mut(&name) {
                decls.retain(|decl| decl.file != file);
            }
            if let Some(impls) = self.impls.get_mut(&name) {
                impls.retain(|item| item.file != file);
            }
            if let Some(occurrences) = self.occurrences.get_mut(&name) {
                occurrences.retain(|(other, _)| *other != file);
            }
        }
        let modules = self
            .files
            .get_mut(file.0 as usize)
            .map_or_default(|info| std::mem::take(&mut info.use_modules));
        for module in modules {
            if let Some(module) = self.modules.get_mut(module.0 as usize) {
                module.uses.retain(|entry| entry.file != file);
            }
        }
    }

    /// The names of the macros that a file declares.
    fn macros_of(&self, file: FileId) -> Vec<Name> {
        let names = self
            .files
            .get(file.0 as usize)
            .map_or(&[][..], |info| &info.names);
        names
            .iter()
            .copied()
            .filter(|name| {
                self.decls.get(name).is_some_and(|decls| {
                    decls
                        .iter()
                        .any(|decl| decl.kind == Kind::Macro && decl.file == file)
                })
            })
            .collect()
    }

    fn new(declarations_only: bool) -> Index {
        Index {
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
        }
    }

    fn push_module(&mut self, name: Name, parent: Option<ModId>, crate_id: u32) -> ModId {
        let id = ModId(u32::try_from(self.modules.len()).unwrap_or(u32::MAX));
        self.modules.push(Module {
            children: Vec::new(),
            crate_id,
            name,
            parent,
            uses: Vec::new(),
        });
        id
    }

    fn set_names(&mut self, file: FileId, mut names: Vec<Name>) {
        names.sort_unstable_by_key(|name| name.0);
        names.dedup();
        if let Some(info) = self.files.get_mut(file.0 as usize) {
            info.names = names;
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
    pub fn is_item(self) -> bool {
        !matches!(self, Kind::Field | Kind::Method | Kind::Variant)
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
struct Collect<'a> {
    calls: Vec<RawCall>,
    decls: Vec<RawDecl>,
    impls: Vec<RawImpl>,
    /// The inline modules around the node.
    modules: Vec<String>,
    owner: Option<String>,
    /// The offset of `text` in the file: a macro body is parsed alone.
    shift: u32,
    text: &'a str,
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
            end: offset(name.end_byte()) + self.shift,
            kind,
            modules: self.modules.clone(),
            name: self.text.get(name.byte_range()).unwrap_or("").to_string(),
            owner,
            start: offset(name.start_byte()) + self.shift,
            trait_name,
        });
    }
}

#[derive(Default)]
struct Interner {
    ids: HashMap<Box<str>, Name>,
    names: Vec<Box<str>>,
}

impl Interner {
    fn intern(&mut self, text: &str) -> Name {
        if let Some(name) = self.ids.get(text) {
            return *name;
        }
        let name = Name(u32::try_from(self.names.len()).unwrap_or(u32::MAX));
        self.names.push(text.into());
        self.ids.insert(text.into(), name);
        name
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
            if let Some(path) = node.child_by_field_name("path") {
                inner.extend(segments(path, text));
            }
            if let Some(list) = node.child_by_field_name("list") {
                flatten_use(list, text, &inner, out);
            }
        }
        "use_as_clause" => {
            let mut path = prefix.to_vec();
            if let Some(inner) = node.child_by_field_name("path") {
                path.extend(segments(inner, text));
            }
            strip_self(&mut path);
            let alias = node
                .child_by_field_name("alias")
                .and_then(|alias| text.get(alias.byte_range()));
            out.push((alias.map(str::to_string), path));
        }
        "use_list" => {
            for child in parse::children(node) {
                flatten_use(child, text, prefix, out);
            }
        }
        "use_wildcard" => {
            let mut path = prefix.to_vec();
            if let Some(inner) = parse::children(node).first() {
                path.extend(segments(*inner, text));
            }
            out.push((None, path));
        }
        _ => {}
    }
}

/// The `.rs` files of a folder. It skips the files that git ignores, and `target`.
pub fn rust_files(dir: &Path) -> Vec<PathBuf> {
    ignore::WalkBuilder::new(dir)
        .filter_entry(|entry| entry.file_name() != "target")
        .build()
        .flatten()
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .map(ignore::DirEntry::into_path)
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect()
}

/// The segments of a path node: `a::b::c` gives `a`, `b`, `c`.
#[must_use]
pub fn segments(node: Node<'_>, text: &str) -> Vec<String> {
    match node.kind() {
        "generic_type" => node
            .child_by_field_name("type")
            .map_or_default(|inner| segments(inner, text)),
        "scoped_identifier" | "scoped_type_identifier" => {
            let mut result = node
                .child_by_field_name("path")
                .map_or_default(|path| segments(path, text));
            if let Some(name) = node.child_by_field_name("name") {
                result.push(text.get(name.byte_range()).unwrap_or("").to_string());
            }
            result
        }
        _ => vec![text.get(node.byte_range()).unwrap_or("").to_string()],
    }
}

/// Collects the declarations of a node and of its children.
fn collect(node: Node<'_>, ctx: &mut Collect<'_>) {
    for child in parse::children(node) {
        collect_item(child, ctx);
    }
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
        if let Some(name) = field.child_by_field_name("name") {
            ctx.push(name, Kind::Field, Some(owner.to_string()), None);
        }
    }
}

fn collect_impl(node: Node<'_>, ctx: &mut Collect<'_>) {
    let type_name = node
        .child_by_field_name("type")
        .and_then(|item| parse::type_name(item, ctx.text))
        .map(str::to_string);
    let trait_name = node
        .child_by_field_name("trait")
        .and_then(|item| parse::type_name(item, ctx.text))
        .map(str::to_string);
    if let Some(type_name) = &type_name {
        ctx.impls.push(RawImpl {
            start: offset(node.start_byte()) + ctx.shift,
            trait_name: trait_name.clone(),
            type_name: type_name.clone(),
        });
    }
    if let Some(body) = node.child_by_field_name("body") {
        let saved = (
            std::mem::replace(&mut ctx.owner, type_name),
            std::mem::replace(&mut ctx.trait_name, trait_name),
        );
        collect(body, ctx);
        (ctx.owner, ctx.trait_name) = saved;
    }
}

fn collect_item(node: Node<'_>, ctx: &mut Collect<'_>) {
    let kind = match node.kind() {
        "associated_type" | "type_item" => Kind::TypeAlias,
        "const_item" => Kind::Const,
        "enum_item" => Kind::Enum,
        "expression_statement" => {
            // `name!();` at item level is a statement for tree-sitter.
            let call = parse::children(node)
                .into_iter()
                .find(|child| child.kind() == "macro_invocation");
            if let Some(call) = call {
                collect_macro_body(call, ctx);
            }
            return;
        }
        "foreign_mod_item" => {
            if let Some(body) = node.child_by_field_name("body") {
                collect(body, ctx);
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
            if let Some(argument) = node.child_by_field_name("argument") {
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
            return;
        }
        _ => return,
    };
    let name = match node.child_by_field_name("name") {
        None => return,
        Some(name) => name,
    };
    let name_text = ctx.text.get(name.byte_range()).unwrap_or("").to_string();
    ctx.push(name, kind, ctx.owner.clone(), ctx.trait_name.clone());
    match kind {
        Kind::Enum => collect_variants(node, &name_text, ctx),
        Kind::Mod => {
            if let Some(body) = node.child_by_field_name("body") {
                ctx.modules.push(name_text);
                collect(body, ctx);
                ctx.modules.pop();
            }
        }
        Kind::Struct | Kind::Union => collect_fields(node, &name_text, ctx),
        Kind::Trait => {
            if let Some(body) = node.child_by_field_name("body") {
                let saved = (ctx.owner.replace(name_text), ctx.trait_name.take());
                collect(body, ctx);
                (ctx.owner, ctx.trait_name) = saved;
            }
        }
        _ => {}
    }
}

/// The items in the body of a macro call at item level, such as `cfg_sync! { … }` of tokio.
/// The body is parsed alone, as a list of items.
fn collect_macro_body(node: Node<'_>, ctx: &mut Collect<'_>) {
    let tree_node = match parse::children(node)
        .into_iter()
        .find(|child| child.kind() == "token_tree")
    {
        None => return,
        Some(tree_node) => tree_node,
    };
    let start = tree_node.start_byte() + 1;
    let end = tree_node.end_byte().saturating_sub(1);
    let body = match ctx.text.get(start..end) {
        None => return,
        Some(body) => body,
    };
    if body.trim().is_empty() {
        let name = node
            .child_by_field_name("macro")
            .filter(|name| name.kind() == "identifier");
        if let Some(name) = name.and_then(|name| ctx.text.get(name.byte_range())) {
            ctx.calls.push(RawCall {
                modules: ctx.modules.clone(),
                name: name.to_string(),
            });
        }
        return;
    }
    let tree = match parse::parse(body) {
        None => return,
        Some(tree) => tree,
    };
    let mut inner = Collect {
        calls: Vec::new(),
        decls: Vec::new(),
        impls: Vec::new(),
        modules: ctx.modules.clone(),
        owner: ctx.owner.clone(),
        shift: ctx.shift + offset(start),
        text: body,
        trait_name: ctx.trait_name.clone(),
        uses: Vec::new(),
    };
    collect(tree.root_node(), &mut inner);
    let known: Vec<u32> = inner.decls.iter().map(|decl| decl.start).collect();
    for (keyword, name) in keyword_names(tree_node) {
        let start = offset(name.start_byte());
        if !known.contains(&start) {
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
            out.push((offset(current.start_byte()), offset(current.end_byte())));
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
        ctx.push(name, Kind::Variant, Some(owner.to_string()), None);
        let variant_name = ctx.text.get(name.byte_range()).unwrap_or("").to_string();
        collect_fields(variant, &variant_name, ctx);
    }
}

/// The text of a file, for the names of its occurrences. A dependency has none.
fn kept_text(text: String, declarations_only: bool) -> String {
    if declarations_only {
        return String::new();
    }
    text
}

/// The names after an item keyword at the top of a macro body: `bitflags! { pub struct Mode:
/// u32 { … } }` is not Rust, but it declares `Mode`.
fn keyword_names(token_tree: Node<'_>) -> Vec<(Kind, Node<'_>)> {
    let mut cursor = token_tree.walk();
    let tokens: Vec<Node<'_>> = token_tree.children(&mut cursor).collect();
    tokens
        .windows(2)
        .filter_map(|pair| {
            let kind = match pair[0].kind() {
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
            (pair[1].kind() == "identifier").then_some((kind, pair[1]))
        })
        .collect()
}

/// The items of the first rule of the `macro_rules!` whose name starts at an offset.
fn macro_items(text: &str, name_start: u32) -> Option<Items> {
    let tree = parse::parse(text)?;
    let start = name_start as usize;
    let definition = tree
        .root_node()
        .descendant_for_byte_range(start, start)?
        .parent()?;
    let rule = parse::children(definition)
        .into_iter()
        .find(|child| child.kind() == "macro_rule")?;
    let body = rule.child_by_field_name("right")?;
    let inner_start = body.start_byte() + 1;
    let inner = text.get(inner_start..body.end_byte().saturating_sub(1))?;
    let inner_tree = parse::parse(inner)?;
    let mut ctx = Collect {
        calls: Vec::new(),
        decls: Vec::new(),
        impls: Vec::new(),
        modules: Vec::new(),
        owner: None,
        shift: offset(inner_start),
        text: inner,
        trait_name: None,
        uses: Vec::new(),
    };
    collect(inner_tree.root_node(), &mut ctx);
    Some(Items {
        decls: ctx.decls,
        impls: ctx.impls,
        uses: ctx.uses,
    })
}

fn offset(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// `use a::{self}` names `a`: the `self` segment goes away.
fn strip_self(path: &mut Vec<String>) {
    if path.len() > 1 && path.last().is_some_and(|last| last == "self") {
        path.pop();
    }
}

fn summarize(path: PathBuf, text: String, declarations_only: bool) -> Option<Summary> {
    let tree = parse::parse(&text)?;
    let mut ctx = Collect {
        calls: Vec::new(),
        decls: Vec::new(),
        impls: Vec::new(),
        modules: Vec::new(),
        owner: None,
        shift: 0,
        text: &text,
        trait_name: None,
        uses: Vec::new(),
    };
    collect(tree.root_node(), &mut ctx);
    let Collect {
        calls,
        decls,
        impls,
        uses,
        ..
    } = ctx;
    let mut occurrences = Vec::new();
    if !declarations_only {
        collect_occurrences(tree.root_node(), &mut occurrences);
    }
    let layout = layout::layout(&path);
    Some(Summary {
        calls,
        items: Items { decls, impls, uses },
        layout,
        occurrences,
        path,
        text: kept_text(text, declarations_only),
    })
}

fn summarize_path(path: &Path, declarations_only: bool) -> Option<Summary> {
    let text = std::fs::read_to_string(path).ok()?;
    summarize(path.to_path_buf(), text, declarations_only)
}
