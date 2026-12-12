//! Starts the local `zed-lite-lsp` binary for the Rust files.

use zed_extension_api::{self as zed, LanguageServerId, Result, settings::LspSettings};

/// The name of the server binary on the `PATH`.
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
        let command = match configured.or_else(|| return worktree.which(BINARY)) {
            None => {
                return Err(format!(
                    "{BINARY} is not on the PATH: run `cargo install --path crates/server`"
                ));
            }
            Some(command) => command,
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
