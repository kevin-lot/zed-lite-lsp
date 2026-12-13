# zed-lite-lsp

A light Rust language server for Zed: definition, references and rename, without a compiler.
The design is in [design/INDEX.md](design/INDEX.md).

- After a change, run `mise run hardening:fix-code`, then `mise run check`.
- A new resolution case comes with a `.case` file in `crates/server/tests/data/resolve/`.
- After a change to the index, measure the memory again (`design/memory-measurement.md`).

@.memory/MEMORY.md
