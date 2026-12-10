//! Find Usages and rename. The cases come from `RsFindUsagesTest`, `RsRenameTest` and
//! `RsInheritanceTest` of Lite. `<ref>` marks the cursor.

// In a test module: clippy.toml then allows `expect()` and `unwrap()` in the helpers too.
#[cfg(test)]
mod common;

use common::{Fixture, text_of};

const API: &str = "pub trait Api { fn run(&self); }\npub fn g<T: Api>(t: T) { t.run(); }";

const IMPLS: &str = "use crate::api::Api;
pub struct A;
pub struct B<T>(T);
pub struct Other;
impl Api for A { fn run(&self) {} }
impl<T> Api for B<T> { fn run(&self) {} }
impl Other { fn run(&self) {} }
fn f(a: A, b: B<u8>, o: Other, d: &dyn Api) { a.run(); b.run(); o.run(); d.run(); Api::run(&a); <A as Api>::run(&a); }";

/// The implementations after a rename of `run` to `start`: `Other::run` is inherent.
fn impls_after(code: &str) -> String {
    code.replace("run", "start")
        .replace("Other { fn start", "Other { fn run")
        .replace("o.start", "o.run")
}

#[test]
fn local_binding_has_local_usages() {
    let fixture = Fixture::new("fn f() { let <ref>x = 1; x + x; } fn g() { let x = 2; x; }");
    assert_eq!(fixture.usages(), ["lib.rs:20", "lib.rs:24"]);
}

#[test]
fn project_scope_finds_every_usage() {
    let fixture = Fixture::new(
        "//- src/lib.rs\nmod util; mod a; mod b;\n//- src/util.rs\npub fn <ref>helper() {}\n//- src/a.rs\nfn f() { crate::util::helper(); crate::util::helper(); }\n//- src/b.rs\nfn g() { crate::util::helper(); }",
    );
    let files: Vec<String> = fixture
        .usages()
        .iter()
        .map(|usage| usage.split(':').next().unwrap().to_string())
        .collect();
    assert_eq!(files, ["a.rs", "a.rs", "b.rs"]);
}

#[test]
fn rename_across_files() {
    let fixture = Fixture::new(
        "//- src/util.rs\npub fn h<ref>elper() {}\n//- src/lib.rs\nmod util; use util::helper; fn f() { helper(); }",
    );
    let files = fixture.renamed("assist");
    assert_eq!(text_of(&files, "src/util.rs"), "pub fn assist() {}");
    assert_eq!(
        text_of(&files, "src/lib.rs"),
        "mod util; use util::assist; fn f() { assist(); }"
    );
}

#[test]
fn rename_field_through_method_access() {
    let fixture = Fixture::new(
        "struct S { va<ref>l: i32 } impl S { fn get(&self) -> i32 { self.val } } fn f(s: S) { S { val: 1 }; s.val; }",
    );
    let files = fixture.renamed("value");
    assert_eq!(
        text_of(&files, "src/lib.rs"),
        "struct S { value: i32 } impl S { fn get(&self) -> i32 { self.value } } fn f(s: S) { S { value: 1 }; s.value; }"
    );
}

#[test]
fn rename_from_an_implementation_renames_the_trait_and_the_other_implementations() {
    let at = IMPLS.find("fn run").unwrap();
    let at = IMPLS[at + 1..].find("fn run").unwrap() + at + 1 + 4;
    let marked = format!("{}<ref>{}", &IMPLS[..at], &IMPLS[at..]);
    let fixture = Fixture::new(&format!(
        "//- src/lib.rs\nmod api; mod imp;\n//- src/api.rs\n{API}\n//- src/imp.rs\n{marked}"
    ));
    let files = fixture.renamed("start");
    assert_eq!(text_of(&files, "src/imp.rs"), impls_after(IMPLS));
    assert_eq!(text_of(&files, "src/api.rs"), API.replace("run", "start"));
}

#[test]
fn rename_from_the_trait_renames_the_implementations_and_the_calls() {
    let marked = API.replacen("run", "r<ref>un", 1);
    let fixture = Fixture::new(&format!(
        "//- src/lib.rs\nmod api; mod imp;\n//- src/api.rs\n{marked}\n//- src/imp.rs\n{IMPLS}"
    ));
    let files = fixture.renamed("start");
    assert_eq!(text_of(&files, "src/api.rs"), API.replace("run", "start"));
    assert_eq!(text_of(&files, "src/imp.rs"), impls_after(IMPLS));
}

#[test]
fn rename_function_updates_calls() {
    let fixture = Fixture::new("fn fo<ref>o() {} fn main() { foo(); self::foo(); }");
    assert_eq!(
        text_of(&fixture.renamed("bar"), "src/lib.rs"),
        "fn bar() {} fn main() { bar(); self::bar(); }"
    );
}

#[test]
fn rename_local_keeps_other_bindings() {
    let fixture = Fixture::new("fn f() { let x<ref> = 1; let y = x + 1; { let x = 2; x; } }");
    assert_eq!(
        text_of(&fixture.renamed("z"), "src/lib.rs"),
        "fn f() { let z = 1; let y = z + 1; { let x = 2; x; } }"
    );
}

#[test]
fn rename_of_an_associated_const_from_its_implementation() {
    let fixture = Fixture::new(
        "trait Tr { const N: u8; }\nstruct S;\nimpl Tr for S { const <ref>N: u8 = 1; }\nfn f() { S::N; }",
    );
    assert_eq!(
        text_of(&fixture.renamed("M"), "src/lib.rs"),
        "trait Tr { const M: u8; }\nstruct S;\nimpl Tr for S { const M: u8 = 1; }\nfn f() { S::M; }"
    );
}

#[test]
fn rename_of_an_inherent_function_leaves_the_trait_alone() {
    let code = "trait Tr { fn run(&self); }\nstruct S;\nstruct O;\nimpl Tr for S { fn run(&self) {} }\nimpl O { fn ru<ref>n(&self) {} }\nfn f(o: O) { o.run(); }";
    let expected = code.replace("ru<ref>n", "go").replace("o.run", "o.go");
    assert_eq!(
        text_of(&Fixture::new(code).renamed("go"), "src/lib.rs"),
        expected
    );
}

#[test]
fn rename_refuses_a_keyword() {
    let fixture = Fixture::new("fn ki<ref>nd() {}");
    let reference = fixture.case.reference.as_ref().unwrap();
    for keyword in ["type", "fn", "self", "gen"] {
        let result = zed_lite_lsp::query::rename(
            &fixture.world,
            &fixture.path(&reference.path),
            reference.offset,
            keyword,
        );
        assert!(result.is_err(), "{keyword} was accepted");
    }
}

#[test]
fn rename_refuses_a_name_that_is_not_an_identifier() {
    let fixture = Fixture::new("fn fo<ref>o() {}");
    let reference = fixture.case.reference.as_ref().unwrap();
    let result = zed_lite_lsp::query::rename(
        &fixture.world,
        &fixture.path(&reference.path),
        reference.offset,
        "a-b",
    );
    assert!(result.is_err());
}
