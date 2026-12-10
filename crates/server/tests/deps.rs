//! Dependencies from a temporary Cargo registry: versions, renames, library paths and the
//! files of a dependency that the editor opens.

// In a test module: clippy.toml then allows `expect()` and `unwrap()` in the helpers too.
#[cfg(test)]
mod common;

use std::fs;

use common::Project;
use zed_lite_lsp::query;

const LOCK_HEAD: &str = "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n";

#[test]
fn a_crlf_file_of_a_dependency_still_gives_answers() {
    let lock = format!("{LOCK_HEAD}{}", registry_package("dep", "1.0.0"));
    let mut project = Project::new(&[
        ("project/Cargo.lock", &lock),
        ("project/src/lib.rs", "use dep::Api;\n"),
        (
            "registry/index/dep-1.0.0/Cargo.toml",
            "[package]\nname = \"dep\"\n",
        ),
        (
            "registry/index/dep-1.0.0/src/lib.rs",
            "mod api;\r\npub use api::Api;\r\n",
        ),
        ("registry/index/dep-1.0.0/src/api.rs", "pub struct Api;\n"),
    ]);
    project.definition("project/src/lib.rs", "dep::Api");
    let lib = project.path("registry/index/dep-1.0.0/src/lib.rs");
    // The editor sends LF line ends.
    project
        .world
        .open(&lib, "mod api;\npub use api::Api;\n".to_string());
    assert_eq!(
        project.definition("registry/index/dep-1.0.0/src/lib.rs", "pub use api::Api"),
        ["dep-1.0.0/src/api.rs"]
    );
}

#[test]
fn a_dependency_added_later_resolves_after_a_reload() {
    let mut project = Project::new(&[
        ("project/Cargo.lock", LOCK_HEAD),
        ("project/src/lib.rs", "use late::Item;\n"),
        (
            "registry/index/late-0.1.0/Cargo.toml",
            "[package]\nname = \"late\"\n",
        ),
        ("registry/index/late-0.1.0/src/lib.rs", "pub struct Item;\n"),
    ]);
    assert_eq!(
        project.definition("project/src/lib.rs", "late::Item"),
        Vec::<String>::new()
    );
    let lock = project.path("project/Cargo.lock");
    fs::write(
        &lock,
        format!("{LOCK_HEAD}{}", registry_package("late", "0.1.0")),
    )
    .unwrap();
    project.world.reload_dependencies(&lock);
    assert_eq!(
        project.definition("project/src/lib.rs", "late::Item"),
        ["late-0.1.0/src/lib.rs"]
    );
}

#[test]
fn a_file_outside_a_project_is_a_root_alone() {
    let mut project = Project::new(&[
        ("loose/notes.rs", "fn f() {}\n"),
        ("loose/other.rs", "fn g() {}\n"),
        ("project/src/lib.rs", "\n"),
    ]);
    let notes = project.path("loose/notes.rs");
    project.world.open(&notes, "fn f() {}\n".to_string());
    let root = project.world.roots.last().unwrap();
    assert_eq!(root.dir, notes);
    assert_eq!(root.index.stats().files, 1);
}

#[test]
fn a_library_outside_src_is_indexed() {
    let lock = format!("{LOCK_HEAD}{}", registry_package("flat", "0.1.0"));
    let project = Project::new(&[
        ("project/Cargo.lock", &lock),
        ("project/src/lib.rs", "use flat::inner::Item;\n"),
        (
            "registry/index/flat-0.1.0/Cargo.toml",
            "[package]\nname = \"flat\"\n[lib]\npath = \"lib.rs\"\n",
        ),
        ("registry/index/flat-0.1.0/inner.rs", "pub struct Item;\n"),
        ("registry/index/flat-0.1.0/lib.rs", "pub mod inner;\n"),
    ]);
    assert_eq!(
        project.definition("project/src/lib.rs", "inner::Item"),
        ["index/flat-0.1.0/inner.rs"]
    );
}

#[test]
fn a_renamed_dependency_uses_its_library_and_not_a_binary() {
    let lock = format!("{LOCK_HEAD}{}", registry_package("bar-tool", "1.0.0"));
    let project = Project::new(&[
        ("project/Cargo.lock", &lock),
        (
            "project/Cargo.toml",
            "[package]\nname = \"app\"\n[dependencies]\nfoo = { version = \"1\", package = \"bar-tool\" }\n",
        ),
        ("project/src/lib.rs", "use foo::Thing;\n"),
        (
            "registry/index/bar-tool-1.0.0/Cargo.toml",
            "[package]\nname = \"bar-tool\"\n[lib]\nname = \"bar\"\n",
        ),
        (
            "registry/index/bar-tool-1.0.0/src/bin/aaa.rs",
            "pub struct Thing;\nfn main() {}\n",
        ),
        (
            "registry/index/bar-tool-1.0.0/src/lib.rs",
            "pub struct Thing;\n",
        ),
    ]);
    assert_eq!(
        project.definition("project/src/lib.rs", "foo::Thing"),
        ["bar-tool-1.0.0/src/lib.rs"]
    );
}

#[test]
fn a_version_missing_on_disk_leaves_the_other_one() {
    let lock = format!(
        "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"bitflags 1.3.2\",\n]\n{}{}",
        registry_package("bitflags", "1.3.2"),
        registry_package("bitflags", "2.4.0"),
    );
    let project = Project::new(&[
        ("project/Cargo.lock", &lock),
        ("project/src/lib.rs", "use bitflags::Flags;\n"),
        (
            "registry/index/bitflags-2.4.0/Cargo.toml",
            "[package]\nname = \"bitflags\"\n",
        ),
        (
            "registry/index/bitflags-2.4.0/src/lib.rs",
            "pub struct Flags;\n",
        ),
    ]);
    assert_eq!(
        project.definition("project/src/lib.rs", "bitflags::Flags"),
        ["bitflags-2.4.0/src/lib.rs"]
    );
}

#[test]
fn an_edited_file_of_a_dependency_gives_no_answer() {
    let lock = format!("{LOCK_HEAD}{}", registry_package("dep", "1.0.0"));
    let mut project = Project::new(&[
        ("project/Cargo.lock", &lock),
        ("project/src/lib.rs", "use dep::Api;\n"),
        (
            "registry/index/dep-1.0.0/Cargo.toml",
            "[package]\nname = \"dep\"\n",
        ),
        (
            "registry/index/dep-1.0.0/src/lib.rs",
            "mod api;\npub use api::Api;\n",
        ),
        ("registry/index/dep-1.0.0/src/api.rs", "pub struct Api;\n"),
    ]);
    project.definition("project/src/lib.rs", "dep::Api");
    let lib = project.path("registry/index/dep-1.0.0/src/lib.rs");
    let disk = fs::read_to_string(&lib).unwrap();
    project.world.open(&lib, format!("// New.\n{disk}"));
    assert_eq!(project.world.text(&lib).unwrap(), disk);
    // The buffer differs from the disk: no answer rather than a wrong one.
    assert_eq!(
        project.definition("registry/index/dep-1.0.0/src/lib.rs", "pub use api::Api"),
        Vec::<String>::new()
    );
    project.world.open(&lib, disk);
    assert_eq!(
        project.definition("registry/index/dep-1.0.0/src/lib.rs", "pub use api::Api"),
        ["dep-1.0.0/src/api.rs"]
    );
}

#[test]
fn an_open_file_of_a_dependency_makes_no_root_and_cannot_be_renamed() {
    let lock = format!("{LOCK_HEAD}{}", registry_package("dep", "1.0.0"));
    let mut project = Project::new(&[
        ("project/Cargo.lock", &lock),
        ("project/src/lib.rs", "use dep::Api;\n"),
        (
            "registry/index/dep-1.0.0/Cargo.toml",
            "[package]\nname = \"dep\"\n",
        ),
        (
            "registry/index/dep-1.0.0/src/lib.rs",
            "mod api;\npub use api::Api;\n",
        ),
        ("registry/index/dep-1.0.0/src/api.rs", "pub struct Api;\n"),
    ]);
    let lib = project.path("registry/index/dep-1.0.0/src/lib.rs");
    project.world.open(&lib, fs::read_to_string(&lib).unwrap());
    assert_eq!(project.world.roots.len(), 1);
    // Go to Definition works in the file of the dependency.
    assert_eq!(
        project.definition("registry/index/dep-1.0.0/src/lib.rs", "pub use api::Api"),
        ["dep-1.0.0/src/api.rs"]
    );
    let text = fs::read_to_string(&lib).unwrap();
    let offset = text.find("Api").unwrap();
    assert!(query::rename(&project.world, &lib, offset, "Other").is_err());
}

fn registry_package(name: &str, version: &str) -> String {
    format!(
        "\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"
    )
}

#[test]
fn the_highest_version_wins_when_no_package_names_one() {
    let lock = format!(
        "{LOCK_HEAD}{}{}",
        registry_package("bitflags", "2.10.0"),
        registry_package("bitflags", "2.9.1"),
    );
    let project = Project::new(&[
        ("project/Cargo.lock", &lock),
        ("project/src/lib.rs", "use bitflags::Flags;\n"),
        (
            "registry/index/bitflags-2.9.1/Cargo.toml",
            "[package]\nname = \"bitflags\"\n",
        ),
        (
            "registry/index/bitflags-2.9.1/src/lib.rs",
            "pub struct Flags;\n",
        ),
        (
            "registry/index/bitflags-2.10.0/Cargo.toml",
            "[package]\nname = \"bitflags\"\n",
        ),
        (
            "registry/index/bitflags-2.10.0/src/lib.rs",
            "pub struct Flags;\n",
        ),
    ]);
    assert_eq!(
        project.definition("project/src/lib.rs", "bitflags::Flags"),
        ["bitflags-2.10.0/src/lib.rs"]
    );
}

#[test]
fn the_version_that_the_project_uses_wins() {
    let lock = format!(
        "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"bitflags 1.3.2\",\n]\n{}{}",
        registry_package("bitflags", "1.3.2"),
        registry_package("bitflags", "2.4.0"),
    );
    let project = Project::new(&[
        ("project/Cargo.lock", &lock),
        ("project/Cargo.toml", "[package]\nname = \"app\"\n"),
        ("project/src/lib.rs", "use bitflags::Flags;\n"),
        (
            "registry/index/bitflags-1.3.2/Cargo.toml",
            "[package]\nname = \"bitflags\"\n",
        ),
        (
            "registry/index/bitflags-1.3.2/src/lib.rs",
            "pub struct Flags;\n",
        ),
        (
            "registry/index/bitflags-2.4.0/Cargo.toml",
            "[package]\nname = \"bitflags\"\n",
        ),
        (
            "registry/index/bitflags-2.4.0/src/lib.rs",
            "pub struct Flags;\n",
        ),
    ]);
    assert_eq!(
        project.definition("project/src/lib.rs", "bitflags::Flags"),
        ["bitflags-1.3.2/src/lib.rs"]
    );
}
