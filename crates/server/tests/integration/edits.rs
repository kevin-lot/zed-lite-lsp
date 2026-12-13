//! The index after the editor changes, opens or closes files.

use std::fs;
use std::path::Path;

use zed_lite_lsp::offset::to_usize;
use zed_lite_lsp::query;
use zed_lite_lsp::world::Src;

use crate::common::{Fixture, definition};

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
fn a_deleted_module_file_is_no_target() {
    let mut fixture = Fixture::new("//- src/lib.rs\nmod util;\n//- src/util.rs\npub fn f() {}");
    let util = fixture.path(Path::new("src/util.rs"));
    fs::remove_file(&util).unwrap();
    fixture.world.reload(&util);
    // The `mod` item is its own target: the file is gone.
    assert_eq!(
        definition(&fixture, "src/lib.rs", "mod util"),
        ["lib.rs:util"]
    );
}

#[test]
fn a_file_deleted_then_created_keeps_its_id() {
    let mut fixture = Fixture::new("//- src/lib.rs\nmod util;\n//- src/util.rs\npub fn f() {}");
    let util = fixture.path(Path::new("src/util.rs"));
    let files = fixture.world.index(Src::Root(0)).unwrap().stats().files;
    for _ in 0..5_u8 {
        fs::remove_file(&util).unwrap();
        fixture.world.reload(&util);
        fs::write(&util, "pub fn f() {}").unwrap();
        fixture.world.reload(&util);
    }
    assert_eq!(
        fixture.world.index(Src::Root(0)).unwrap().stats().files,
        files
    );
    assert_eq!(definition(&fixture, "src/lib.rs", "mod util"), ["util.rs:"]);
}

#[test]
fn an_unsaved_change_above_the_macro_keeps_the_expansion_in_place() {
    let mut fixture = Fixture::new(MACRO_CALL);
    let items = fixture.path(Path::new("src/items.rs"));
    let text = format!("// A new line.\n{}", fs::read_to_string(&items).unwrap());
    fixture.world.open(&items, text);
    let lib = fixture.path(Path::new("src/lib.rs"));
    let source = fs::read_to_string(&lib).unwrap();
    let offset = source.find("_: Deserialize").unwrap() + 3;
    let found = query::definition(&fixture.world, &lib, offset);
    assert_eq!(found.len(), 1);
    let target = fixture.world.text(&found[0].path).unwrap();
    let range = to_usize(found[0].start)..to_usize(found[0].end);
    assert_eq!(target.get(range).unwrap(), "Deserialize");
}

#[test]
fn edit_of_the_macro_file_keeps_the_expansion() {
    let mut fixture = Fixture::new(MACRO_CALL);
    let items = fixture.path(Path::new("src/items.rs"));
    let text = fs::read_to_string(&items).unwrap();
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
    let text = fs::read_to_string(&lib).unwrap();
    let files = fixture.world.index(Src::Root(0)).unwrap().stats().files;
    for _ in 0..20_u8 {
        fixture.world.open(&lib, text.clone());
    }
    let after = fixture.world.index(Src::Root(0)).unwrap().stats().files;
    assert_eq!(after, files);
    assert_eq!(
        definition(&fixture, "src/lib.rs", "f(_: Deserialize"),
        ["items.rs:Deserialize"]
    );
}
