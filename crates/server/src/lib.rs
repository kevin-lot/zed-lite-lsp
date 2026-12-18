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

/// The version of the release: the `package` job of `ci.yml` gives it to `mise run local:package`.
pub const VERSION: &str = version(option_env!("RELEASE_VERSION"));

/// A pull request gives an empty `RELEASE_VERSION`, and a computer gives none: both are `0.0.0`.
const fn version(release: Option<&'static str>) -> &'static str {
    match release {
        Some(version) if !version.is_empty() => return version,
        _ => return env!("CARGO_PKG_VERSION"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_has_its_version() {
        assert_eq!(version(Some("1.3.0")), "1.3.0");
    }

    #[test]
    fn no_release_version_is_0_0_0() {
        assert_eq!(version(None), "0.0.0");
        assert_eq!(version(Some("")), "0.0.0");
    }
}
