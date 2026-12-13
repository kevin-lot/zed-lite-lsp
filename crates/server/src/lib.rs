//! A light language server for Rust: go to definition, references and rename.

pub mod console;
pub mod index;
pub mod layout;
pub mod line_index;
pub mod offset;
pub mod parse;
pub mod query;
pub mod resolve;
pub mod server;
pub mod world;

/// The version of the release. `mise-tasks/local/package` reads it from the git tag.
pub const VERSION: &str = match option_env!("ZED_LITE_LSP_VERSION") {
    None => env!("CARGO_PKG_VERSION"),
    Some(version) => version,
};
