# Architecture

How the server is built, and the rules for new code.

## Process

Zed starts one server for each window. The server speaks LSP over stdio, with `lsp-server` and
`lsp-types`. It handles the messages in order, on one thread. Only the transport of `lsp-server`
and the build of an index use other threads.

New code does not add a dependency to tokio or to a compiler crate (`rustc_*`, `ra_ap_*`).

## Modules

The code of the server is in `crates/server/src`. `crates/exit` gives the names of the early exits,
`or_error()` on a `Result` and `or_none()` on an `Option`, before each `?`. The server and the
extension use it.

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

## Roots

Each workspace folder is a root, with its own index. The names of one root never resolve to the
items of another root.

When the editor opens a file outside all the roots and dependencies, `World::ensure_root` makes a
new root: the nearest folder with `.git`, else the outermost folder with `Cargo.toml`, else the
file alone.

## A request

1. `server.rs` converts the URI and the position to a path and a byte offset.
2. `World::locate` finds the root and the index of the file. A file of a dependency uses the
   index of the dependency and a root that uses it.
3. `Resolver::new` starts a resolver for this request. It has a parse cache (128 files), a depth
   guard (32), a step budget (200 000) and a memo of the module lookups.
4. `query.rs` resolves the identifier at the offset.
   - Definition: the targets of the name.
   - References: the occurrences of the name in the index of the root, each one resolved, kept
     when it has the same target. The related items (trait and impl items) count as the same
     target.
   - Rename: a check of the new name, then the references. Past the step budget, the rename is
     refused: it would not be complete.
5. The resolver drops at the end of the request, with all the syntax trees. New code keeps no
   syntax tree after a request.

## Errors

The error types use `thiserror`. The code of the server uses no `anyhow`, no `Box<dyn Error>` and no
`String` as an error.

| Type | What it tells |
|---|---|
| `RenameError` (`query.rs`) | Why a rename is refused. |
| `RequestError` (`server.rs`) | Why a request has no result. `code()` gives the code of the LSP answer. |
| `ServeError` (`server.rs`) | Why the server stops. |

- The message of a variant contains the message of its cause. Show an error with `{error}`, not with
  its chain of sources: the cause would show two times.
- `#[from]` is only for an error type of this project. For the others, write `.map_err(…)`: the
  line tells what failed.
- The extension keeps `String`: `zed_extension_api::Result` asks for it. The helpers of the tests
  also keep it.

## Index

For each file of a root, the index keeps the declarations, the `use` items, the `impl` blocks and
the offset of each identifier. It skips the files that git ignores, and `target/`.

`Index::build` parses the files on 8 threads at most, then merges the summaries on one thread.
Each index has its own interner: the names of two indexes compare as strings.

For a root, the index also keeps the items in the function bodies and in the values of the
constants (`Decl::in_block`). A lookup in a module ignores them: only their block can name them. An
`impl` in a block applies to its type everywhere, as in Rust.

A change to a file (`didChange`, or the file watcher) replaces the summary of this file only.
The index expands a macro called without arguments again only when the file of the call or the file
of the macro changes. Each call keeps its items in its own expansion file: a change removes them,
then the expansion adds them again.

After a change to the index, [measure the memory](memory-measurement.md) again.

## Dependencies

`layout::dependencies` reads all the `Cargo.lock` and `Cargo.toml` files of a root to find the
packages and their renames (`gtk = { package = "gtk4" }`). The sources of a package are in
`$CARGO_HOME/registry/src`. A change to one of these files reads the dependencies of the root
again.

`World.deps` keeps the dependency indexes, shared by all the roots. `DepStore::id` indexes a
dependency the first time that a path names its crate, or that a request comes from one of its
files. It indexes only the library, and keeps no occurrences: Find References and Rename do not go
into the dependencies.

## Extension

The extension, in `extension/`, gives Zed the command of the server. It takes the first one of:

1. `lsp.zed-lite-lsp.binary.path` in the settings of Zed.
2. `zed-lite-lsp` on the `PATH`.
3. The server of the last GitHub release (`extension/src/download.rs`). The extension looks for a
   new release at each start of the server, downloads it into its working folder, then removes the
   old version. Without the network, it starts the version that it has.

## Release

Each commit of `main` is a release (`.github/workflows/release.yml`). The version comes from the
Conventional Commits since the last tag. Only `generated:hardening:create-tag` chooses it:
`release.yml` gives it to the `version` input of `ci.yml`, whose `package` job gives it to
`mise run local:package` in `RELEASE_VERSION`. The server reads it when it builds (`VERSION` in
`crates/server/src/lib.rs`). No other task looks for a git tag. A pull request gives an empty
`RELEASE_VERSION`, and a computer gives none: in the two cases, the version is `0.0.0`.

The release has one file, `zed-lite-lsp-x86_64-unknown-linux-gnu.gz`: `mise run local:package`
makes it, and `asset_name` of `download.rs` looks for this name. A new platform changes the two.

The extension is not in the release: Zed builds a dev extension from its source folder.

## Tests

The integration tests are one binary, in `crates/server/tests/integration`. `common.rs` has their
helpers. The unit tests are in the files of `src`.

| Test | What it checks |
|---|---|
| `resolve.rs` | The `.case` files of `tests/data/resolve/`: a `<ref>` must resolve to the `<def>`. Most come from `RsResolveTest` of Lite. |
| `usages.rs` | Find References and Rename, from `RsFindUsagesTest`, `RsRenameTest` and `RsInheritanceTest` of Lite. |
| `deps.rs` | The dependencies, from a temporary Cargo registry: versions, renames, library paths, and the files that the editor opens. |
| `edits.rs` | The index after the editor changes, opens or closes files. |
| `playground.rs` | The playground of Lite (`tests/data/playground.case`). |
| `lsp.rs` | The server over an in-memory connection. |

A new resolution case comes with a `.case` file in `crates/server/tests/data/resolve/`. The test
data uses `.case` files and not `.rs` files: the markers are not valid Rust.
