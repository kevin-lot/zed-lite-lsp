# zed-lite-lsp

A light Rust language server for Zed: definition, references and rename, without a compiler.
The design is in [design/DESIGN.md](design/DESIGN.md).

- Run `mise run check` before you say that a change is done.
- A new resolution case comes with a `.case` file in `crates/server/tests/data/resolve/`.
- After a change to the index, measure the memory again (`doc/memory-measurement.md`).

@.memory/MEMORY.md

<!-- >>> hardening -->
Load the skill `/hardening` before you change code, and follow its last step when the change is done.
<!-- <<< hardening -->
