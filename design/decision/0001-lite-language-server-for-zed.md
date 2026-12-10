# 0001. A light Rust language server for Zed
- Date: 2026-12-10
- Status: accepted

## Context
Zed with rust-analyzer uses about 2.7 GB of RAM for two small projects. IntelliJ with Lite uses
about 1.5 GB. Zed alone uses about 355 MB. Lite shows that a resolver without a compiler gives
correct results for most navigation in Rust code.

The user needs three features: Go to Definition, Find References and Rename. The user does not
need diagnostics, completion or type checks in the editor: `cargo` and `clippy` give them.

The target is Zed with a server of 30 to 60 MB: about 0.4 GB in total.

## Decision

### Rust, tree-sitter and lsp-server
The server is in Rust. It parses with `tree-sitter-rust`. It speaks LSP with `lsp-server` and
`lsp-types`, the crates of rust-analyzer. The protocol runs over stdio.

### No tokio
The server is synchronous, on one thread. The work is CPU work, with one client and one
channel. `lsp-server` uses crossbeam channels. The index of a root uses `std::thread::scope`,
with 8 threads at most. tokio adds memory and complexity, and no gain here.

### One process for each window, one index for each root
Zed starts one server for each window. Each workspace folder is a root, with its own index.
A root is the nearest folder with `.git`, or the outermost folder with `Cargo.toml`. The names
of one root never resolve to the items of another root. A root can have many `Cargo.lock`
files: the server reads all of them.

### A permanent name index
For each file of a root, the index keeps:

- The declarations: name, kind, module, place.
- The `use` items and the `impl` blocks.
- The occurrences of each identifier: name and offset.

The names are interned. Find References reads the occurrences of the name, then resolves each
one: it does not parse the files that do not contain the name.

### No syntax trees in memory
The server keeps no syntax tree. A request parses the files that it needs, with a cache of 128
files for the time of the request. tree-sitter parses a file in a few milliseconds.

### Dependencies: declarations only, indexed on demand
A dependency is a package of `Cargo.lock`, found in `$CARGO_HOME/registry/src`. The server
indexes it the first time that a path names its crate. For a dependency it keeps the
declarations, the `use` items and the `impl` blocks, but no occurrences: Find References and
Rename do not go into dependencies. The renames of `Cargo.toml` (`gtk = { package = "gtk4" }`)
apply.

### Resolution by scope and module path
The resolver is a port of the Rust resolver of Lite. It resolves:

- Local bindings, by scope.
- Paths, by modules, `use` items, globs, re-exports and `crate`, `self`, `super`.
- Fields and methods, by a simple type inference: the type of a binding, of a call, of a field.
- Trait and impl items, with `Self`, generics and bounds.
- `macro_rules!`, the items in the body of a macro called at item level, and the macros of
  `#[macro_export]`.

When the type of a receiver is unknown, the resolver takes the fields and methods with the
same name in the same Cargo package, as Lite does.

## Other options

### rust-analyzer with less memory
Its settings (`cargo.buildScripts`, `procMacro`, `cachePriming`) reduce the memory, but the
server still keeps the full semantic model of the crates, of their dependencies and of `std`.

### An LSP server in Kotlin, from the code of Lite
A JVM needs some hundreds of MB. This loses most of the gain.

### Keep the syntax trees
This makes the requests faster, but it costs about 10 times the size of the source in memory.
The requests are already fast enough.

### Index all the dependencies at the start
Measured: 344 MB and 15 s for the 310 dependencies of `lokal-drive`. The code uses only about
37 of them.

## Consequences
- The results are good for most code, but not exact. [limits.md](../limits.md) lists the
  cases that fail.
- New code keeps no syntax tree after a request.
- New code does not add a dependency to tokio or to a compiler crate (`rustc_*`, `ra_ap_*`).
- A new resolution case comes with a `.case` test in `crates/server/tests/data/resolve/`.
- The memory is measured again after a change to the index:
  [doc/memory-measurement.md](../../doc/memory-measurement.md).
