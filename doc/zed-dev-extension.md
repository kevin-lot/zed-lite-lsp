# Install the Zed dev extension

The extension only starts the `zed-lite-lsp` binary. Install the binary first, then the extension,
then turn off rust-analyzer.

## 1. Install the server

```bash
cargo install --locked --path crates/server
```

The binary goes to `~/.cargo/bin`. Make sure that this folder is on the `PATH` of Zed. If Zed
starts from the desktop, the `PATH` of your login shell applies.

## 2. Install the extension

Zed builds the extension to WebAssembly. It needs `rustup`: a Rust that mise installs alone is
not sufficient for Zed.

1. In Zed, open the command palette and run `zed: extensions`.
2. Click **Install Dev Extension**.
3. Select the `extension/` folder of this repository.

Zed shows the extension "Lite LSP" with the tag "dev". If the build fails, run
`zed: open log` and read the lines of the extension.

## 3. Use the server for Rust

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

To use a binary that is not on the `PATH`, give its path:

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

After a change to the server, run `cargo install` again, then run `editor: restart language
server`. After a change to the extension, click **Rebuild** on the extension in
`zed: extensions`.

## Remove

1. Remove the `language_servers` setting.
2. Uninstall the extension in `zed: extensions`.
3. Run `cargo uninstall zed-lite-lsp`.
