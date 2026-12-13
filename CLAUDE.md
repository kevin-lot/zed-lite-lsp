# zed-lite-lsp

A light Rust language server for Zed: definition, references and rename, without a compiler.
The design is in [design/INDEX.md](design/INDEX.md).

- After a change, run `mise run hardening:fix-code`, then `mise run local:check`.
- Each `?` follows `.or_error()` or `.or_none()` (`crates/exit`): the reader of one line knows
  what leaves the function. Keep a `match` when a case does something different.
- Each merge to `main` publishes a release, and the CI creates its tag: never push a tag. `feat`
  gives a minor version, a breaking change (`!`) a major version, the other types a patch.
- A new resolution case comes with a `.case` file in `crates/server/tests/data/resolve/`.
- After a change to the index, measure the memory again (`design/memory-measurement.md`).

@.memory/MEMORY.md
