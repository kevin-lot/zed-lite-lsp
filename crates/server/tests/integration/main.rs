//! The tests of the server on files in a temporary folder.
//!
//! One binary for all the tests: each of them uses a part of `common`.

// In test modules: clippy.toml then allows `expect()` and `unwrap()` in the helpers too.
#[cfg(test)]
mod common;
#[cfg(test)]
mod deps;
#[cfg(test)]
mod edits;
#[cfg(test)]
mod lsp;
#[cfg(test)]
mod playground;
#[cfg(test)]
mod resolve;
#[cfg(test)]
mod usages;
