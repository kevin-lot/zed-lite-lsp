//! The index after the editor changes, opens or closes files.

// In a test module: clippy.toml then allows `expect()` and `unwrap()` in the helpers too.
#[cfg(test)]
mod common;

use std::path::Path;

use common::{Fixture, definition};
use zed_lite_lsp::world::Src;

const MACRO_CALL: &str = "//- src/lib.rs
mod items;
crate_root!();
fn f(_: Deserialize) {}
//- src/items.rs
#[macro_export]
macro_rules! crate_root {
    () => {
        pub struct Deserialize;
    };
}";

#[test]
fn edit_of_the_macro_file_keeps_the_expansion() {
    let mut fixture = Fixture::new(MACRO_CALL);
    let items = fixture.path(Path::new("src/items.rs"));
    let text = std::fs::read_to_string(&items).unwrap();
    fixture.world.open(&items, text);
    assert_eq!(
        definition(&fixture, "src/lib.rs", "f(_: Deserialize"),
        ["items.rs:Deserialize"]
    );
}

#[test]
fn edits_of_a_caller_keep_the_expansion_and_the_file_count() {
    let mut fixture = Fixture::new(MACRO_CALL);
    let lib = fixture.path(Path::new("src/lib.rs"));
    let text = std::fs::read_to_string(&lib).unwrap();
    let files = fixture.world.index(Src::Root(0)).unwrap().stats().files;
    for _ in 0..20 {
        fixture.world.open(&lib, text.clone());
    }
    let after = fixture.world.index(Src::Root(0)).unwrap().stats().files;
    assert_eq!(after, files);
    assert_eq!(
        definition(&fixture, "src/lib.rs", "f(_: Deserialize"),
        ["items.rs:Deserialize"]
    );
}
