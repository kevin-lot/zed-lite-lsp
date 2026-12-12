//! Go to definition on the cases of `tests/data/resolve`.
//!
//! The cases come from the resolve tests of the Rust module of Lite. `<ref>` marks the
//! reference, `<def>` the expected target. A case without `<def>` expects no target.
//! `//- path` starts a file. Without a header, the file is `src/lib.rs`. The cases are `.case`
//! files: the markers make them invalid Rust.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::common::run_case;

/// web-sys has 1700 `pub use gen_X::*` in one module: each lookup must stay fast.
#[test]
fn a_module_of_many_globs() {
    let mut modules = String::new();
    for number in 0..2000_u32 {
        writeln!(
            modules,
            "mod gen_{number} {{ pub struct S{number}; }} pub use gen_{number}::*;"
        )
        .unwrap();
    }
    let code = format!(
        "{modules}mod gen_last {{ pub struct <def>Last; }} pub use gen_last::*;\nfn f(_: <ref>Last) {{}}\n"
    );
    let start = Instant::now();
    run_case(&code).unwrap();
    let elapsed = start.elapsed();
    assert!(elapsed.as_secs() < 5, "too slow: {elapsed:?}");
}

#[test]
fn resolve_cases() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/resolve");
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| return entry.unwrap().path())
        .collect();
    paths.sort();
    let mut failures = String::new();
    for path in &paths {
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        match run_case(&fs::read_to_string(path).unwrap()) {
            Err(message) => {
                writeln!(failures, "{name}: {message}").unwrap();
            }
            Ok(()) => {}
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} cases fail:\n{failures}",
        failures.lines().count(),
        paths.len()
    );
}
