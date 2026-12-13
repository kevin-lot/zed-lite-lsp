//! The requests of the editor: definition, references and rename, in byte offsets.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use crate::offset::{to_u32, to_usize};
use crate::resolve::{self, Def, Res, Resolver};
use crate::world::{Src, World};

/// The strict and the reserved keywords of Rust 2024: a rename to one of them breaks the code.
const KEYWORDS: [&str; 52] = [
    "Self", "abstract", "as", "async", "await", "become", "box", "break", "const", "continue",
    "crate", "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if",
    "impl", "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub",
    "ref", "return", "self", "static", "struct", "super", "trait", "true", "try", "type", "typeof",
    "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

/// A range of a file, in bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loc {
    pub end: u32,
    pub path: PathBuf,
    pub start: u32,
}

/// The targets of the name at an offset.
pub fn definition(world: &World, path: &Path, offset: usize) -> Vec<Loc> {
    let (root, src) = match world.locate(path) {
        None => return Vec::new(),
        Some(found) => found,
    };
    let resolver = Resolver::new(world, root);
    let ctx = match resolver.ctx_of_path(src, path) {
        None => return Vec::new(),
        Some(ctx) => ctx,
    };
    let node = match resolve::ident_at(&ctx.parsed, offset) {
        None => return Vec::new(),
        Some(node) => node,
    };
    let is_mod_name = node.parent().is_some_and(|parent| {
        return parent.kind() == "mod_item"
            && parent.child_by_field_name("body").is_none()
            && parent.child_by_field_name("name") == Some(node);
    });
    if is_mod_name {
        let start_of_file = resolver
            .mod_item_target(&ctx, node)
            .and_then(|res| match res {
                Res::Item(..) | Res::Local(_) => return None,
                Res::Module(module_src, module) => {
                    return resolver.module_file(module_src, module).map(|file| {
                        return Def {
                            end: 0,
                            file,
                            src: module_src,
                            start: 0,
                        };
                    });
                }
            });
        match start_of_file {
            None => {}
            Some(def) => return location(world, def).into_iter().collect(),
        }
    }
    let mut seen = HashSet::new();
    return resolver
        .resolve_node(&ctx, node)
        .iter()
        .filter_map(|res| return resolver.def(res))
        .filter(|def| return seen.insert(*def))
        .filter_map(|def| return location(world, def))
        .collect();
}

/// The range of the name that a rename would change, when the name can be renamed.
pub fn prepare_rename(world: &World, path: &Path, offset: usize) -> Option<Loc> {
    let (root, src) = match world.locate(path) {
        None => return None,
        Some(value) => value,
    };
    let resolver = Resolver::new(world, root);
    let ctx = match resolver.ctx_of_path(src, path) {
        None => return None,
        Some(ctx) => ctx,
    };
    let node = match resolve::ident_at(&ctx.parsed, offset) {
        None => return None,
        Some(node) => node,
    };
    let targets = resolver.resolve_node(&ctx, node);
    return renamable(&resolver, &targets).then(|| {
        return Loc {
            end: to_u32(node.end_byte()),
            path: path.to_path_buf(),
            start: to_u32(node.start_byte()),
        };
    });
}

/// The usages of the name at an offset, in the root of the file.
pub fn references(
    world: &World,
    path: &Path,
    offset: usize,
    include_declaration: bool,
) -> Vec<Loc> {
    let (root, src) = match world.locate(path) {
        None => return Vec::new(),
        Some(found) => found,
    };
    let resolver = Resolver::new(world, root);
    let ctx = match resolver.ctx_of_path(src, path) {
        None => return Vec::new(),
        Some(ctx) => ctx,
    };
    let node = match resolve::ident_at(&ctx.parsed, offset) {
        None => return Vec::new(),
        Some(node) => node,
    };
    let targets = resolver.resolve_node(&ctx, node);
    return usages(&resolver, &targets, include_declaration);
}

/// The edits of a rename, by file.
///
/// # Errors
///
/// When the new name is not an identifier, when the name at the offset cannot be renamed, or when
/// the request uses its budget before the last usage.
pub fn rename(
    world: &World,
    path: &Path,
    offset: usize,
    new_name: &str,
) -> Result<BTreeMap<PathBuf, Vec<Loc>>, String> {
    if !is_identifier(new_name) {
        return Err(format!("`{new_name}` is not a Rust identifier"));
    }
    let (root, src) = match world.locate(path).ok_or("the file is not in a root") {
        Err(error) => return Err(error.into()),
        Ok(value) => value,
    };
    let resolver = Resolver::new(world, root);
    let ctx = match resolver
        .ctx_of_path(src, path)
        .ok_or("the file is not indexed")
    {
        Err(error) => return Err(error.into()),
        Ok(ctx) => ctx,
    };
    let node = match resolve::ident_at(&ctx.parsed, offset).ok_or("no name at the cursor") {
        Err(error) => return Err(error.into()),
        Ok(node) => node,
    };
    let targets = resolver.resolve_node(&ctx, node);
    if !renamable(&resolver, &targets) {
        return Err(
            "this name cannot be renamed: it is outside the project, or a module file".to_owned(),
        );
    }
    let found = usages(&resolver, &targets, true);
    if resolver.exhausted() {
        return Err("this name has too many usages: the rename would not be complete".to_owned());
    }
    let mut edits: BTreeMap<PathBuf, Vec<Loc>> = BTreeMap::new();
    for loc in found {
        edits.entry(loc.path.clone()).or_default().push(loc);
    }
    return Ok(edits);
}

/// The text of the name of a target.
fn def_name(resolver: &Resolver<'_>, def: Def) -> Option<String> {
    if def.start == def.end {
        return None;
    }
    let ctx = match resolver.ctx(def.src, def.file) {
        None => return None,
        Some(ctx) => ctx,
    };
    let text = match ctx.parsed.text.get(to_usize(def.start)..to_usize(def.end)) {
        None => return None,
        Some(text) => text,
    };
    return Some(text.to_owned());
}

/// True for a name that Rust accepts as an identifier: not a keyword, not `_`.
fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .is_some_and(|letter| return letter == '_' || letter.is_alphabetic());
    return first_ok
        && chars.all(|letter| return letter == '_' || letter.is_alphanumeric())
        && name != "_"
        && !KEYWORDS.contains(&name);
}

fn location(world: &World, def: Def) -> Option<Loc> {
    let index = match world.index(def.src) {
        None => return None,
        Some(index) => index,
    };
    return index.file_path(def.file).map(|path| {
        return Loc {
            end: def.end,
            path: path.to_path_buf(),
            start: def.start,
        };
    });
}

/// True when all the targets are in the project, and none is a module file.
fn renamable(resolver: &Resolver<'_>, targets: &[Res]) -> bool {
    return !targets.is_empty()
        && targets.iter().all(|res| match res {
            Res::Item(..) | Res::Local(_) => return matches!(res.src(), Src::Root(_)),
            Res::Module(src, module) => {
                return matches!(src, Src::Root(_))
                    && resolver.module_file(*src, *module).is_none();
            }
        });
}

/// The occurrences of the root that resolve to one of the targets.
fn usages(resolver: &Resolver<'_>, targets: &[Res], include_declaration: bool) -> Vec<Loc> {
    let mut all: Vec<Res> = targets.to_vec();
    for target in targets {
        all.extend(resolver.related(target));
    }
    let defs: HashSet<Def> = all
        .iter()
        .filter_map(|res| return resolver.def(res))
        .collect();
    let src = Src::Root(resolver.root());
    let index = match resolver.world().index(src) {
        None => return Vec::new(),
        Some(index) => index,
    };
    let names: BTreeSet<String> = defs
        .iter()
        .filter_map(|def| return def_name(resolver, *def))
        .collect();
    let only_locals = all.iter().all(|res| match res {
        Res::Item(item_src, decl) => return resolver.is_confined(*item_src, decl),
        Res::Local(_) => return true,
        Res::Module(..) => return false,
    });
    let local_files: HashSet<_> = defs.iter().map(|def| return def.file).collect();
    let mut found = Vec::new();
    for name in &names {
        for (file, start) in index.occurrences(name) {
            if only_locals && !local_files.contains(file) {
                continue;
            }
            let ctx = match resolver.ctx(src, *file) {
                None => continue,
                Some(ctx) => ctx,
            };
            let node = match resolve::ident_at(&ctx.parsed, to_usize(*start)) {
                None => continue,
                Some(node) => node,
            };
            let hit = resolver
                .resolve_node(&ctx, node)
                .iter()
                .filter_map(|res| return resolver.def(res))
                .any(|def| return defs.contains(&def));
            let usage = Def {
                end: to_u32(node.end_byte()),
                file: *file,
                src,
                start: *start,
            };
            if hit && (include_declaration || !defs.contains(&usage)) {
                found.extend(location(resolver.world(), usage));
            }
        }
    }
    found.sort_by(|left, right| {
        return (&left.path, left.start).cmp(&(&right.path, right.start));
    });
    found.dedup();
    return found;
}
