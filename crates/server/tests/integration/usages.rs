//! Find Usages and rename. The cases come from `RsFindUsagesTest`, `RsRenameTest` and
//! `RsInheritanceTest` of Lite. `<ref>` marks the cursor.

use std::fmt::Write as _;

use zed_lite_lsp::query::{self, RenameError};

use crate::common::{Fixture, text_of};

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
    return code
        .replace("run", "start")
        .replace("Other { fn start", "Other { fn run")
        .replace("o.start", "o.run");
}

#[test]
fn in_a_cycle_of_globs_each_usage_is_found() {
    let fixture = Fixture::new(
        "//- src/lib.rs\nmod a; mod b; mod c; pub use a::*; pub use b::*; pub use c::*; fn f(_: Thing) {}\n//- src/a.rs\nuse super::*; fn g(_: Thing) {}\n//- src/b.rs\nuse super::*; fn h(_: Thing) {}\n//- src/c.rs\npub struct <ref>Thing;",
    );
    let files: Vec<String> = fixture
        .usages()
        .iter()
        .map(|usage| return usage.split(':').next().unwrap().to_owned())
        .collect();
    assert_eq!(files, ["a.rs", "b.rs", "lib.rs"]);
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
        .map(|usage| return usage.split(':').next().unwrap().to_owned())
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
    let (at, _) = IMPLS.match_indices("run").nth(1).unwrap();
    let (before, after) = IMPLS.split_at(at);
    let marked = format!("{before}<ref>{after}");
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
fn rename_of_a_field_in_a_function_leaves_the_other_functions_alone() {
    let other = "fn g() { struct S { val: u8 } let s = S { val: 1 }; s.val; }";
    let fixture = Fixture::new(&format!(
        "fn f() {{ struct S {{ va<ref>l: u8 }} let s = S {{ val: 1 }}; s.val; }} {other}"
    ));
    assert_eq!(
        text_of(&fixture.renamed("value"), "src/lib.rs"),
        format!("fn f() {{ struct S {{ value: u8 }} let s = S {{ value: 1 }}; s.value; }} {other}")
    );
}

/// The other file uses the budget of a request: the rename must not read it.
#[test]
fn rename_of_a_method_in_a_function_reads_only_its_file() {
    let calls = ".next()".repeat(10);
    let mut code = "//- src/lib.rs\nmod other; fn f() { struct L; impl L { fn ne<ref>xt(&self) {} } L.next(); }\n//- src/other.rs\nstruct S; impl S { fn next(&self) -> S { S } }\n".to_owned();
    for number in 0..2_000_u32 {
        writeln!(code, "fn f{number}(s: S) {{ s{calls}; }}").unwrap();
    }
    let fixture = Fixture::new(&code);
    assert_eq!(
        text_of(&fixture.renamed("follow"), "src/lib.rs"),
        "mod other; fn f() { struct L; impl L { fn follow(&self) {} } L.follow(); }"
    );
}

/// Each usage sees all the mocks: their visibility must be computed once.
#[test]
fn rename_of_a_method_with_many_mocks_stays_in_the_budget() {
    let mut code = "struct S; impl S { fn ca<ref>ll(&self) {} }\n".to_owned();
    for number in 0..450_u32 {
        writeln!(
            code,
            "fn mock{number}() {{ struct M; impl M {{ fn call(&self) {{}} }} }}"
        )
        .unwrap();
    }
    for number in 0..500_u32 {
        writeln!(code, "fn f{number}() {{ let h = |x| x.call(); }}").unwrap();
    }
    let files = Fixture::new(&code).renamed("run");
    let text = text_of(&files, "src/lib.rs");
    assert_eq!(text.matches("x.run()").count(), 500);
    assert_eq!(text.matches("fn call").count(), 450);
}

#[test]
fn rename_of_a_trait_method_renames_the_implementation_in_a_function() {
    let fixture = Fixture::new(
        "trait Tr { fn r<ref>un(&self); } fn f() { struct S; impl Tr for S { fn run(&self) {} } S.run(); }",
    );
    assert_eq!(
        text_of(&fixture.renamed("start"), "src/lib.rs"),
        "trait Tr { fn start(&self); } fn f() { struct S; impl Tr for S { fn start(&self) {} } S.start(); }"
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

/// A rename that stops at the budget of steps would change only a part of the usages.
#[test]
fn rename_past_the_budget_is_refused() {
    let calls = ".next()".repeat(10);
    let mut code = "struct S; impl S { fn ne<ref>xt(&self) -> S { S } }\n".to_owned();
    for number in 0..2_000_u32 {
        writeln!(code, "fn f{number}(s: S) {{ s{calls}; }}").unwrap();
    }
    let fixture = Fixture::new(&code);
    let reference = fixture.case.reference.as_ref().unwrap();
    let path = fixture.path(&reference.path);
    let result = query::rename(&fixture.world, &path, reference.offset, "follow");
    assert_eq!(result, Err(RenameError::TooManyUsages));
}

#[test]
fn rename_refuses_a_keyword() {
    let fixture = Fixture::new("fn ki<ref>nd() {}");
    let reference = fixture.case.reference.as_ref().unwrap();
    for keyword in ["type", "fn", "self", "gen"] {
        let result = query::rename(
            &fixture.world,
            &fixture.path(&reference.path),
            reference.offset,
            keyword,
        );
        assert_eq!(result, Err(RenameError::NotIdentifier(keyword.to_owned())));
    }
}

#[test]
fn rename_refuses_a_name_that_is_not_an_identifier() {
    let fixture = Fixture::new("fn fo<ref>o() {}");
    let reference = fixture.case.reference.as_ref().unwrap();
    let result = query::rename(
        &fixture.world,
        &fixture.path(&reference.path),
        reference.offset,
        "a-b",
    );
    assert_eq!(result, Err(RenameError::NotIdentifier("a-b".to_owned())));
}
