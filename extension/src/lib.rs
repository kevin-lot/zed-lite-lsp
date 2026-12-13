//! Starts the `zed-lite-lsp` server for the Rust files.

mod download;

use zed_extension_api::{self as zed, LanguageServerId, Result, settings::LspSettings};

/// The name of the server binary on the `PATH`, and the start of its name in a release.
const BINARY: &str = "zed-lite-lsp";

struct LiteLsp;

impl zed::Extension for LiteLsp {
    fn language_server_command(
        &mut self,
        id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<zed::Command> {
        // A path in the settings wins: `lsp.zed-lite-lsp.binary.path`.
        let binary = LspSettings::for_worktree(id.as_ref(), worktree)
            .ok()
            .and_then(|settings| return settings.binary);
        let configured = binary
            .as_ref()
            .and_then(|binary| return binary.path.clone());
        let args = binary
            .and_then(|binary| return binary.arguments)
            .unwrap_or_default();
        // Then the `PATH`, for a server that a developer builds. Else the last release.
        let local = configured.or_else(|| return worktree.which(BINARY));
        let command = match local.map_or_else(|| return download::server(id), Ok) {
            Err(error) => return Err(error),
            Ok(command) => command,
        };
        return Ok(zed::Command {
            args,
            command,
            env: worktree.shell_env(),
        });
    }

    fn new() -> Self {
        return Self;
    }
}

zed::register_extension!(LiteLsp);
