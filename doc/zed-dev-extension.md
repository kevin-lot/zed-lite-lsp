# Install the Zed dev extension

The extension starts the server, `zed-lite-lsp`. Install the extension, then turn off
rust-analyzer.

## 1. Install the extension

Zed builds the extension to WebAssembly. It needs `rustup`, with Rust 1.100 or later: a Rust that
mise installs alone is not sufficient for Zed.

1. In Zed, open the command palette and run `zed: extensions`.
2. Click **Install Dev Extension**.
3. Select the `extension/` folder of this repository.

Zed shows the extension "Lite LSP" with the tag "dev". If the build fails, run
`zed: open log` and read the lines of the extension.

## 2. Use the server for Rust

Open the settings (`zed: open settings`) and add:

```json
{
  "languages": {
    "Rust": {
      "language_servers": ["zed-lite-lsp", "!rust-analyzer"]
    }
  }
}
```

`!rust-analyzer` stops rust-analyzer for Rust. Without it, Zed starts the two servers, and the
memory gain is lost.

## 3. Choose the server

On Linux x86-64 with glibc 2.34 or later (Fedora 35, Ubuntu 22.04, Debian 12), there is nothing to
do: the extension downloads the server of the last release, and looks for a new release each time
that the server starts.

On another computer, or to use your own build, install the server:

```bash
cargo install --locked --path crates/server
```

The binary goes to `~/.cargo/bin`. Make sure that this folder is on the `PATH` of Zed. If Zed
starts from the desktop, the `PATH` of your login shell applies. A server on the `PATH` comes
before the download: the extension does not update it.

To use a binary that is not on the `PATH`, give its path. It comes before the two others:

```json
{
  "lsp": {
    "zed-lite-lsp": {
      "binary": { "path": "/home/me/src/zed-lite-lsp/target/release/zed-lite-lsp" }
    }
  }
}
```

## 4. Make sure that it works

1. Open a Rust project in Zed.
2. Put the cursor on a name and press `F12` (Go to Definition).
3. Run `zed: open log`. The server writes a line for each folder of the project that it
   indexes: `zed-lite-lsp: indexed <folder> in <time>`.

## Update

- The downloaded server: run `editor: restart language server`, or start Zed again.
- Your own build: run `cargo install` again, then `editor: restart language server`.
- The extension: get the last commit of this repository, then click **Rebuild** on the extension in
  `zed: extensions`.

To go from your own build to the downloaded server, run `cargo uninstall zed-lite-lsp` and remove
`lsp.zed-lite-lsp.binary` from the settings.

## Remove

1. Remove the `language_servers` setting.
2. Uninstall the extension in `zed: extensions`.
3. If you installed the server yourself, run `cargo uninstall zed-lite-lsp`.
