//! The binary: the language server over stdio, or the measurement of the index.

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use tree_sitter::Node;
use zed_lite_lsp::VERSION;
use zed_lite_lsp::console::{self, Elapsed};
use zed_lite_lsp::index;
use zed_lite_lsp::offset::to_usize;
use zed_lite_lsp::parse::{self, Parsed};
use zed_lite_lsp::query;
use zed_lite_lsp::server;
use zed_lite_lsp::world::{Src, World};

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
fn at_place(command: &str, args: &[String]) -> io::Result<ExitCode> {
    let place = args.first().map_or_default(String::as_str);
    let mut parts = place.rsplitn(3, ':');
    let column = parts
        .next()
        .and_then(|part| return part.parse::<usize>().ok());
    let line = parts
        .next()
        .and_then(|part| return part.parse::<usize>().ok());
    let (path, line, column) = match (parts.next(), line, column) {
        (Some(path), Some(line), Some(column)) => (path, line, column),
        _ => {
            console::error(USAGE);
            return Ok(ExitCode::FAILURE);
        }
    };
    let path = fs::canonicalize(path).unwrap_or_else(|_| return PathBuf::from(path));
    let mut world = World::default();
    world.ensure_root(&path);
    let text = world.text(&path).unwrap_or_default();
    let start: usize = text
        .split_inclusive('\n')
        .take(line.saturating_sub(1))
        .map(str::len)
        .sum();
    let offset = start.saturating_add(column.saturating_sub(1));
    let ask = || match command {
        "references" => return query::references(&world, &path, offset, true),
        _ => return query::definition(&world, &path, offset),
    };
    // The first request can index dependencies: the second one shows the time of a warm server.
    let first_start = Instant::now();
    let locs = ask();
    let first = Elapsed(first_start.elapsed());
    let second_start = Instant::now();
    ask();
    let second = Elapsed(second_start.elapsed());
    console::error(&format!(
        "{} results: first request {first}, second request {second}",
        locs.len()
    ));
    for loc in locs {
        let target = world.text(&loc.path).unwrap_or_default();
        let target_line = line_at(&target, to_usize(loc.start));
        let usage = format!("{}:{target_line}", loc.path.display());
        match console::print(&usage) {
            Err(error) => return Err(error),
            Ok(()) => {}
        }
    }
    return Ok(ExitCode::SUCCESS);
}

/// Indexes folders like the server does, and prints the sizes and the memory of the process.
fn index(args: &[String]) -> io::Result<ExitCode> {
    let deps = args.iter().any(|arg| return arg == "--deps");
    let walk = args.iter().any(|arg| return arg == "--walk");
    let folders: Vec<PathBuf> = args
        .iter()
        .filter(|arg| return !arg.starts_with("--"))
        .map(PathBuf::from)
        .collect();
    if folders.is_empty() {
        console::error(USAGE);
        return Ok(ExitCode::FAILURE);
    }
    let mut world = World::default();
    let roots_start = Instant::now();
    for folder in &folders {
        let root = world.add_root(folder);
        let stats = world
            .index(Src::Root(root))
            .map(|index| return index.stats());
        match stats {
            None => {}
            Some(stats) => {
                let line = format!(
                    "{}: {} files, {} declarations, {} occurrences, {} names",
                    folder.display(),
                    stats.files,
                    stats.declarations,
                    stats.occurrences,
                    stats.names
                );
                match console::print(&line) {
                    Err(error) => return Err(error),
                    Ok(()) => {}
                }
            }
        }
    }
    let roots_time = Elapsed(roots_start.elapsed());
    match console::print(&format!("roots indexed in {roots_time}")) {
        Err(error) => return Err(error),
        Ok(()) => {}
    }
    if deps {
        match index_dependencies(&world) {
            Err(error) => return Err(error),
            Ok(()) => {}
        }
    }
    if walk {
        match measure_walk(&world) {
            Err(error) => return Err(error),
            Ok(()) => {}
        }
    }
    for line in memory_lines() {
        match console::print(&line) {
            Err(error) => return Err(error),
            Ok(()) => {}
        }
    }
    return Ok(ExitCode::SUCCESS);
}

/// Indexes every dependency of the roots, and prints the time.
fn index_dependencies(world: &World) -> io::Result<()> {
    let start = Instant::now();
    world.index_all_dependencies();
    return console::print(&format!(
        "{} dependencies indexed in {}",
        world.indexed_dependencies(),
        Elapsed(start.elapsed())
    ));
}

/// The line of a byte offset, from 1.
fn line_at(text: &str, offset: usize) -> usize {
    return text
        .bytes()
        .take(offset)
        .filter(|byte| return *byte == b'\n')
        .count()
        .saturating_add(1);
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        // The reader of the output can stop before the end: `| head`.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return ExitCode::SUCCESS,
        Err(error) => {
            console::error(&format!("zed-lite-lsp: {error}"));
            return ExitCode::FAILURE;
        }
        Ok(code) => return code,
    }
}

/// Resolves the names of the `use` items, and prints the count and the times.
fn measure_walk(world: &World) -> io::Result<()> {
    let start = Instant::now();
    let walk = walk_uses(world);
    let names = format!(
        "{} of {} names of `use` items resolved, {} dependencies indexed, in {}",
        walk.found,
        walk.asked,
        world.indexed_dependencies(),
        Elapsed(start.elapsed())
    );
    match console::print(&names) {
        Err(error) => return Err(error),
        Ok(()) => {}
    }
    return console::print(&format!(
        "slowest definition: {} at {}",
        Elapsed(walk.slowest),
        walk.slowest_at
    ));
}

/// `VmRSS` (the memory now) and `VmHWM` (the peak) of the process, from `/proc`.
fn memory_lines() -> Vec<String> {
    return fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .filter(|line| return line.starts_with("VmRSS") || line.starts_with("VmHWM"))
        .map(str::to_owned)
        .collect();
}

/// Runs the command of the arguments, or the server without arguments.
fn run(args: &[String]) -> io::Result<ExitCode> {
    let (command, rest) = match args.split_first() {
        None => return Ok(serve()),
        Some(parts) => parts,
    };
    match command.as_str() {
        "--version" => {
            let version = format!("zed-lite-lsp {VERSION}");
            return console::print(&version).map(|()| return ExitCode::SUCCESS);
        }
        "definition" | "references" => return at_place(command, rest),
        "index" => return index(rest),
        _ => {
            console::error(USAGE);
            return Ok(ExitCode::FAILURE);
        }
    }
}

/// Runs the language server over stdio.
fn serve() -> ExitCode {
    match server::run() {
        Err(error) => {
            console::error(&format!("zed-lite-lsp: {error}"));
            return ExitCode::FAILURE;
        }
        Ok(()) => return ExitCode::SUCCESS,
    }
}

/// The offsets of the names that a `use` item brings: `use a::{b, c as d}` gives `b` and `c`.
fn use_names(root: Node<'_>) -> Vec<usize> {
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
            return parent.kind() != "scoped_identifier"
                || parent.child_by_field_name("name") == Some(node);
        });
        if node.kind() == "identifier" && last_of_path {
            found.push(node.start_byte());
        }
        in_use.extend(parse::children(node));
    }
    return found;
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
        .roots()
        .iter()
        .flat_map(|root| return index::rust_files(&root.dir))
        .collect();
    for path in files {
        let parsed = match world.text(&path).and_then(Parsed::new) {
            None => continue,
            Some(parsed) => parsed,
        };
        for offset in use_names(parsed.tree.root_node()) {
            walk.asked = walk.asked.saturating_add(1);
            let line = line_at(&parsed.text, offset);
            let start = Instant::now();
            let found = !query::definition(world, &path, offset).is_empty();
            let elapsed = start.elapsed();
            if elapsed > walk.slowest {
                walk.slowest = elapsed;
                walk.slowest_at = format!("{}:{line}", path.display());
            }
            if found {
                walk.found = walk.found.saturating_add(1);
                continue;
            }
            console::error(&format!("unresolved: {}:{line}", path.display()));
        }
    }
    return walk;
}
