# Architecture

## Modules

All the code is in `crates/server/src`.

| Module | What it does |
|---|---|
| `main.rs` | The binary: the server, and the commands `definition`, `references` and `index`. |
| `server.rs` | The LSP loop: initialize, the requests, the notifications, the file watcher. |
| `world.rs` | The roots, the dependencies and the open files (overlays). |
| `layout.rs` | The Cargo layout: the root of a file, its crate, its module path, the dependencies of `Cargo.lock`. |
| `index.rs` | The index of a root or of a dependency: declarations, `use` items, `impl` blocks, occurrences. |
| `resolve.rs` | The resolver: scopes, paths, types, members, trait items. |
| `query.rs` | Definition, references, rename, built on the resolver. |
| `parse.rs` | The tree-sitter parser, one for each thread. |
| `line_index.rs` | Offsets to LSP positions, in UTF-8 or UTF-16. |
| `offset.rs` | The conversion between `usize` and the `u32` offsets and ids of the index. |
| `console.rs` | The output on the terminal. |

## A request

1. `server.rs` converts the URI and the position to a path and a byte offset.
2. `World::locate` finds the root and the index of the file. A file of a dependency uses the
   index of the dependency and a root that uses it. When the editor opens a file outside all
   roots and dependencies, `World::ensure_root` makes a new root: its project, or the file
   alone.
3. `Resolver::new` starts a resolver for this request. It has a parse cache, a depth guard
   (32), a step budget (200 000) and a memo of the module lookups.
4. `query.rs` resolves the identifier at the offset.
   - Definition: the targets of the name.
   - References: the occurrences of the name in the index of the root, each one resolved, kept
     when it has the same target. The related items (trait and impl items) count as the same
     target.
   - Rename: the references, then a check of the new name.
5. The resolver drops at the end of the request, with all the syntax trees.

## Index

`Index::build` parses the files on 8 threads, then merges the summaries on one thread. Each
index has its own interner: the names of two indexes compare as strings.

A change to a file (`didChange`, or the file watcher) replaces the summary of this file only.
The index expands the macros called without arguments again after each change. Each call keeps
its items in its own expansion file: a change removes them, then the expansion adds them again.

## Dependencies

`World.deps` keeps the dependency indexes, shared by all the roots. `DepStore::id` indexes a
dependency the first time that a path names its crate. It reads the `Cargo.lock` and
`Cargo.toml` files of the root to find the packages and their renames. A change to one of these
files reads the dependencies of the root again.

## Tests

The tests are one binary, in `crates/server/tests/integration`. `common.rs` has their helpers.

| Test | What it checks |
|---|---|
| `resolve.rs` | The `.case` files of `tests/data/resolve/`: a `<ref>` must resolve to the `<def>`. Most come from `RsResolveTest` of Lite. |
| `usages.rs` | Find References and Rename, from `RsFindUsagesTest` and `RsRenameTest` of Lite. |
| `playground.rs` | The playground of Lite (`tests/data/playground.case`). |
| `lsp.rs` | The server over an in-memory connection. |

The test data uses `.case` files and not `.rs` files: the markers are not valid Rust.
