//! The binary: the language server over stdio, or the measurement of the index.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use zed_lite_lsp::index;
use zed_lite_lsp::parse::{self, Parsed};
use zed_lite_lsp::query;
use zed_lite_lsp::server;
use zed_lite_lsp::world::World;

const USAGE: &str = "usage: zed-lite-lsp [--version | definition|references <file>:<line>:<column>
                     | index [--deps | --walk] <folder>...]
  without arguments: the language server, over stdio
  definition, references: indexes the root of the file, then prints the targets or the usages
    of the name (lines and columns count from 1, in bytes)
  index: indexes each folder as a root, then prints the sizes and the memory
    --deps: indexes every dependency of Cargo.lock too
    --walk: goes to the definition of each name of each `use` item, like a user who opens
            each imported dependency";

/// The result of a walk over the `use` items.
struct Walk {
    asked: usize,
    found: usize,
    slowest: Duration,
    slowest_at: String,
}

/// Prints the targets or the usages of the name at a place, like the editor asks for them.
fn at_place(command: &str, args: &[String]) -> ExitCode {
    let place = args.first().map_or_default(String::as_str);
    let mut parts = place.rsplitn(3, ':');
    let column = parts.next().and_then(|part| part.parse::<usize>().ok());
    let line = parts.next().and_then(|part| part.parse::<usize>().ok());
    let (path, line, column) = match (parts.next(), line, column) {
        (Some(path), Some(line), Some(column)) => (path, line, column),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    let mut world = World::default();
    world.ensure_root(&path);
    let text = world.text(&path).unwrap_or_default();
    let start: usize = text
        .split_inclusive('\n')
        .take(line.saturating_sub(1))
        .map(str::len)
        .sum();
    let offset = start + column.saturating_sub(1);
    let ask = || match command {
        "references" => query::references(&world, &path, offset, true),
        _ => query::definition(&world, &path, offset),
    };
    // The first request can index dependencies: the second one shows the time of a warm server.
    let begin = Instant::now();
    let locs = ask();
    let first = begin.elapsed();
    let begin = Instant::now();
    ask();
    eprintln!(
        "{} results: first request {first:?}, second request {:?}",
        locs.len(),
        begin.elapsed()
    );
    for loc in locs {
        let target = world.text(&loc.path).unwrap_or_default();
        let line = target[..loc.start as usize].matches('\n').count() + 1;
        println!("{}:{line}", loc.path.display());
    }
    ExitCode::SUCCESS
}

/// Indexes folders like the server does, and prints the sizes and the memory of the process.
fn index(args: &[String]) -> ExitCode {
    let deps = args.iter().any(|arg| arg == "--deps");
    let walk = args.iter().any(|arg| arg == "--walk");
    let folders: Vec<PathBuf> = args
        .iter()
        .filter(|arg| !arg.starts_with("--"))
        .map(PathBuf::from)
        .collect();
    if folders.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    }
    let mut world = World::default();
    let start = Instant::now();
    for folder in &folders {
        let root = world.add_root(folder);
        let stats = world
            .index(zed_lite_lsp::world::Src::Root(root))
            .map(|index| index.stats());
        if let Some(stats) = stats {
            println!(
                "{}: {} files, {} declarations, {} occurrences, {} names",
                folder.display(),
                stats.files,
                stats.declarations,
                stats.occurrences,
                stats.names
            );
        }
    }
    println!("roots indexed in {:?}", start.elapsed());
    if deps {
        let start = Instant::now();
        world.index_all_dependencies();
        println!(
            "{} dependencies indexed in {:?}",
            world.indexed_dependencies(),
            start.elapsed()
        );
    }
    if walk {
        let start = Instant::now();
        let walk = walk_uses(&world);
        println!(
            "{} of {} names of `use` items resolved, {} dependencies indexed, in {:?}",
            walk.found,
            walk.asked,
            world.indexed_dependencies(),
            start.elapsed()
        );
        println!(
            "slowest definition: {:?} at {}",
            walk.slowest, walk.slowest_at
        );
    }
    for line in memory_lines() {
        println!("{line}");
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => match server::run() {
            Err(err) => {
                eprintln!("zed-lite-lsp: {err}");
                ExitCode::FAILURE
            }
            Ok(()) => ExitCode::SUCCESS,
        },
        Some("--version") => {
            println!("zed-lite-lsp {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(command @ ("definition" | "references")) => at_place(command, &args[1..]),
        Some("index") => index(&args[1..]),
        Some(_) => {
            eprintln!("{USAGE}");
            ExitCode::FAILURE
        }
    }
}

/// `VmRSS` (the memory now) and `VmHWM` (the peak) of the process, from `/proc`.
fn memory_lines() -> Vec<String> {
    std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("VmRSS") || line.starts_with("VmHWM"))
        .map(str::to_string)
        .collect()
}

/// The offsets of the names that a `use` item brings: `use a::{b, c as d}` gives `b` and `c`.
fn use_names(root: tree_sitter::Node<'_>) -> Vec<usize> {
    let mut found = Vec::new();
    let mut stack = vec![root];
    let mut in_use = Vec::new();
    while let Some(node) = stack.pop() {
        match node.kind() {
            "use_declaration" => in_use.extend(parse::children(node)),
            _ => stack.extend(parse::children(node)),
        }
    }
    while let Some(node) = in_use.pop() {
        let last_of_path = node.parent().is_none_or(|parent| {
            parent.kind() != "scoped_identifier" || parent.child_by_field_name("name") == Some(node)
        });
        if node.kind() == "identifier" && last_of_path {
            found.push(node.start_byte());
        }
        in_use.extend(parse::children(node));
    }
    found
}

/// Goes to the definition of the last name of each `use` path of each root file. It prints the
/// names that stay unresolved on stderr.
fn walk_uses(world: &World) -> Walk {
    let mut walk = Walk {
        asked: 0,
        found: 0,
        slowest: Duration::ZERO,
        slowest_at: String::new(),
    };
    let files: Vec<PathBuf> = world
        .roots
        .iter()
        .flat_map(|root| index::rust_files(&root.dir))
        .collect();
    for path in files {
        let parsed = match world.text(&path).and_then(Parsed::new) {
            None => continue,
            Some(parsed) => parsed,
        };
        for offset in use_names(parsed.tree.root_node()) {
            walk.asked += 1;
            let line = parsed.text[..offset].matches('\n').count() + 1;
            let start = Instant::now();
            let found = !query::definition(world, &path, offset).is_empty();
            let elapsed = start.elapsed();
            if elapsed > walk.slowest {
                walk.slowest = elapsed;
                walk.slowest_at = format!("{}:{line}", path.display());
            }
            if found {
                walk.found += 1;
                continue;
            }
            eprintln!("unresolved: {}:{line}", path.display());
        }
    }
    walk
}
