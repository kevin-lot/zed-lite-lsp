//! The requests of the editor: definition, references and rename, in byte offsets.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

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
        parent.kind() == "mod_item"
            && parent.child_by_field_name("body").is_none()
            && parent.child_by_field_name("name") == Some(node)
    });
    if is_mod_name {
        let file = resolver
            .mod_item_target(&ctx, node)
            .and_then(|res| match res {
                Res::Item(..) | Res::Local(_) => None,
                Res::Module(src, module) => {
                    resolver.module_file(src, module).map(|file| (src, file))
                }
            });
        if let Some((src, file)) = file {
            return location(
                world,
                Def {
                    end: 0,
                    file,
                    src,
                    start: 0,
                },
            )
            .into_iter()
            .collect();
        }
    }
    let mut seen = HashSet::new();
    resolver
        .resolve_node(&ctx, node)
        .iter()
        .filter_map(|res| resolver.def(res))
        .filter(|def| seen.insert(*def))
        .filter_map(|def| location(world, def))
        .collect()
}

/// The range of the name that a rename would change, when the name can be renamed.
pub fn prepare_rename(world: &World, path: &Path, offset: usize) -> Option<Loc> {
    let (root, src) = world.locate(path)?;
    let resolver = Resolver::new(world, root);
    let ctx = resolver.ctx_of_path(src, path)?;
    let node = resolve::ident_at(&ctx.parsed, offset)?;
    let targets = resolver.resolve_node(&ctx, node);
    renamable(&resolver, &targets).then(|| Loc {
        end: u32::try_from(node.end_byte()).unwrap_or(u32::MAX),
        path: path.to_path_buf(),
        start: u32::try_from(node.start_byte()).unwrap_or(u32::MAX),
    })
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
    usages(&resolver, &targets, include_declaration)
}

/// The edits of a rename, by file. An error tells why the name cannot be renamed.
pub fn rename(
    world: &World,
    path: &Path,
    offset: usize,
    new_name: &str,
) -> Result<BTreeMap<PathBuf, Vec<Loc>>, String> {
    if !is_identifier(new_name) {
        return Err(format!("`{new_name}` is not a Rust identifier"));
    }
    let (root, src) = world.locate(path).ok_or("the file is not in a root")?;
    let resolver = Resolver::new(world, root);
    let ctx = resolver
        .ctx_of_path(src, path)
        .ok_or("the file is not indexed")?;
    let node = resolve::ident_at(&ctx.parsed, offset).ok_or("no name at the cursor")?;
    let targets = resolver.resolve_node(&ctx, node);
    if !renamable(&resolver, &targets) {
        return Err(
            "this name cannot be renamed: it is outside the project, or a module file".to_string(),
        );
    }
    let mut edits: BTreeMap<PathBuf, Vec<Loc>> = BTreeMap::new();
    for loc in usages(&resolver, &targets, true) {
        edits.entry(loc.path.clone()).or_default().push(loc);
    }
    Ok(edits)
}

/// The text of the name of a target.
fn def_name(resolver: &Resolver<'_>, def: Def) -> Option<String> {
    if def.start == def.end {
        return None;
    }
    let ctx = resolver.ctx(def.src, def.file)?;
    let text = ctx.parsed.text.get(def.start as usize..def.end as usize)?;
    Some(text.to_string())
}

/// True for a name that Rust accepts as an identifier: not a keyword, not `_`.
fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let first_ok = chars.next().is_some_and(|c| c == '_' || c.is_alphabetic());
    first_ok
        && chars.all(|c| c == '_' || c.is_alphanumeric())
        && name != "_"
        && !KEYWORDS.contains(&name)
}

fn location(world: &World, def: Def) -> Option<Loc> {
    let index = world.index(def.src)?;
    Some(Loc {
        end: def.end,
        path: index.file_path(def.file)?.to_path_buf(),
        start: def.start,
    })
}

/// True when all the targets are in the project, and none is a module file.
fn renamable(resolver: &Resolver<'_>, targets: &[Res]) -> bool {
    !targets.is_empty()
        && targets.iter().all(|res| match res {
            Res::Item(src, _) | Res::Local(resolve::Def { src, .. }) => matches!(src, Src::Root(_)),
            Res::Module(src, module) => {
                matches!(src, Src::Root(_)) && resolver.module_file(*src, *module).is_none()
            }
        })
}

/// The occurrences of the root that resolve to one of the targets.
fn usages(resolver: &Resolver<'_>, targets: &[Res], include_declaration: bool) -> Vec<Loc> {
    let mut all: Vec<Res> = targets.to_vec();
    for target in targets {
        all.extend(resolver.related(target));
    }
    let defs: HashSet<Def> = all.iter().filter_map(|res| resolver.def(res)).collect();
    let src = Src::Root(resolver.root);
    let index = match resolver.world.index(src) {
        None => return Vec::new(),
        Some(index) => index,
    };
    let names: HashSet<String> = defs
        .iter()
        .filter_map(|def| def_name(resolver, *def))
        .collect();
    let only_locals = all.iter().all(|res| matches!(res, Res::Local(_)));
    let local_files: HashSet<_> = defs.iter().map(|def| def.file).collect();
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
            let node = match resolve::ident_at(&ctx.parsed, *start as usize) {
                None => continue,
                Some(node) => node,
            };
            let hit = resolver
                .resolve_node(&ctx, node)
                .iter()
                .filter_map(|res| resolver.def(res))
                .any(|def| defs.contains(&def));
            let is_declaration = defs.contains(&Def {
                end: u32::try_from(node.end_byte()).unwrap_or(u32::MAX),
                file: *file,
                src,
                start: *start,
            });
            if hit && (include_declaration || !is_declaration) {
                found.extend(location(
                    resolver.world,
                    Def {
                        end: u32::try_from(node.end_byte()).unwrap_or(u32::MAX),
                        file: *file,
                        src,
                        start: *start,
                    },
                ));
            }
        }
    }
    found.sort_by(|a, b| (&a.path, a.start).cmp(&(&b.path, b.start)));
    found.dedup();
    found
}
