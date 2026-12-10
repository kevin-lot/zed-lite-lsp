//! The Rust playground of Lite (`playground/backend/rust`): a lib and a binary crate.

// In a test module: clippy.toml then allows `expect()` and `unwrap()` in the helpers too.
#[cfg(test)]
mod common;

use std::path::Path;

use common::{Fixture, definition};
use zed_lite_lsp::query;

const PLAYGROUND: &str = include_str!("data/playground.case");

#[test]
fn field_of_a_struct_literal_in_the_binary() {
    let fixture = Fixture::new(PLAYGROUND);
    assert_eq!(
        definition(&fixture, "src/main.rs", "Rectangle { width"),
        ["shapes.rs:width"]
    );
}

#[test]
fn field_on_self() {
    let fixture = Fixture::new(PLAYGROUND);
    assert_eq!(
        definition(&fixture, "src/shapes.rs", "self.radius"),
        ["shapes.rs:radius"]
    );
}

#[test]
fn function_of_the_lib_crate() {
    let fixture = Fixture::new(PLAYGROUND);
    assert_eq!(
        definition(&fixture, "src/main.rs", "Some(big) = largest"),
        ["lib.rs:largest"]
    );
}

#[test]
fn method_on_a_closure_parameter_falls_back_to_the_name() {
    let fixture = Fixture::new(PLAYGROUND);
    let found = definition(&fixture, "src/lib.rs", "a.area");
    assert_eq!(
        found,
        ["shapes.rs:area", "shapes.rs:area", "shapes.rs:area"]
    );
}

#[test]
fn method_on_a_struct_literal() {
    let fixture = Fixture::new(PLAYGROUND);
    assert_eq!(
        definition(&fixture, "src/main.rs", ".scaled"),
        ["shapes.rs:scaled"]
    );
}

#[test]
fn reexport_in_a_use_of_the_lib_crate() {
    let fixture = Fixture::new(PLAYGROUND);
    assert_eq!(
        definition(&fixture, "src/main.rs", "largest, Circle"),
        ["shapes.rs:Circle"]
    );
}

#[test]
fn usages_of_a_struct_cross_the_crates() {
    let fixture = Fixture::new(PLAYGROUND);
    let path = fixture.path(Path::new("src/shapes.rs"));
    let text = std::fs::read_to_string(&path).unwrap();
    let offset = text.find("struct Circle").unwrap() + "struct ".len();
    let mut files: Vec<String> = query::references(&fixture.world, &path, offset, false)
        .iter()
        .map(|loc| loc.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    files.sort();
    files.dedup();
    assert_eq!(files, ["lib.rs", "main.rs", "shapes.rs"]);
}
