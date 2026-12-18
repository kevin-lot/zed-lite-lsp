# zed-lite-lsp

A light language server for Rust, made for [Zed](https://zed.dev). It gives three features:

- Go to Definition.
- Find References.
- Rename.

It uses much less memory than rust-analyzer. It does not compile the code: it parses the files
with tree-sitter and resolves the names by scope and module path. The results are good for most
code, but not exact. The docs, in [doc/DOC.md](doc/DOC.md), list what it does not do.

It is a prototype. The resolver is a port of the Rust support of Lite (an IntelliJ plugin).

## Memory

One process for each Zed window. Measured with two projects open (51 + 2 files):

| Setup | RSS |
|---|---|
| Zed + rust-analyzer | about 2.7 GB |
| IntelliJ + Lite | about 1.5 GB |
| Zed + zed-lite-lsp | about 0.43 GB (Zed 355 MB, server 18 to 75 MB) |

## Install

Clone this repository, install the Zed extension of `extension/` as a dev extension, and turn off
rust-analyzer for Rust. On Linux x86-64, the extension downloads the server of the last release.
The steps, and the other computers, are in [doc/DOC.md](doc/DOC.md).

## Run

Zed starts the server. You can also use the command line, after
`cargo install --locked --path crates/server`:

```bash
zed-lite-lsp definition src/main.rs:12:8
zed-lite-lsp references src/main.rs:12:8
zed-lite-lsp index --walk ~/project-a ~/project-b
```

## Develop

```bash
mise run local:check
```

It checks the format, clippy and the tests. Hardening checks the coding rules, the shell scripts
and the workflows.
It also lints the extension for `wasm32-wasip2`. Each merge to `main` publishes a release.

## License

GPL-3.0-or-later.
