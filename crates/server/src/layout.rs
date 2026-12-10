//! Where a file belongs: its root, its crate and its module path.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// The place of a file in its crate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The name of the crate, as a path uses it (`-` becomes `_`).
    pub crate_name: String,
    /// The file of the crate root (`src/lib.rs`, `src/main.rs`, `tests/a.rs`…).
    pub crate_root: PathBuf,
    /// True for a library crate: other crates can use its name in a path.
    pub lib: bool,
    /// The modules from the crate root to the file: `src/net/tcp.rs` gives `net`, `tcp`.
    pub module_path: Vec<String>,
}

/// The crates of the `Cargo.lock` files of a root, with the folder of their source in the
/// Cargo registry. A root can have more than one Cargo workspace.
#[must_use]
pub fn dependencies(root: &Path) -> HashMap<String, PathBuf> {
    let registries = registry_folders();
    let mut result = HashMap::new();
    let files = ignore::WalkBuilder::new(root)
        .filter_entry(|entry| entry.file_name() != "target")
        .build()
        .flatten()
        .filter(|entry| entry.file_name() == "Cargo.lock" || entry.file_name() == "Cargo.toml")
        .map(ignore::DirEntry::into_path);
    let mut renames = Vec::new();
    for file in files {
        let text = match fs::read_to_string(&file) {
            Err(_) => continue,
            Ok(text) => text,
        };
        match file.file_name().and_then(|name| name.to_str()) {
            Some("Cargo.lock") => read_lock(&text, &registries, &mut result),
            _ => renames.extend(read_renames(&text)),
        }
    }
    for (alias, package) in renames {
        if let Some(dir) = result.get(&package.replace('-', "_")).cloned() {
            result.entry(alias).or_insert(dir);
        }
    }
    result
}

/// The layout of a file. A file outside a crate is its own crate root.
pub fn layout(file: &Path) -> Layout {
    let alone = Layout {
        crate_name: stem(file),
        crate_root: file.to_path_buf(),
        lib: false,
        module_path: Vec::new(),
    };
    let dir = match crate_dir(file) {
        None => return alone,
        Some(dir) => dir,
    };
    let relative = match file.strip_prefix(&dir) {
        Err(_) => return alone,
        Ok(relative) => relative,
    };
    let parts: Vec<String> = relative
        .iter()
        .map(|part| part.to_string_lossy().into_owned())
        .collect();
    let name = crate_name(&dir).unwrap_or_else(|| stem(&dir));
    let src = dir.join("src");
    match parts.first().map(String::as_str) {
        Some("benches" | "examples" | "tests") if parts.len() == 2 => alone_root(file),
        Some("benches" | "examples" | "tests") => {
            let root = dir.join(&parts[0]).join("main.rs");
            modules(name, root, false, &parts[1..])
        }
        Some("src") if parts.len() == 3 && parts[1] == "bin" => alone_root(file),
        Some("src") if parts.len() > 3 && parts[1] == "bin" => {
            let root = src.join("bin").join(&parts[2]).join("main.rs");
            modules(parts[2].replace('-', "_"), root, false, &parts[3..])
        }
        Some("src") => {
            let lib = src.join("lib.rs");
            let rest = &parts[1..];
            if rest == ["main.rs"] || !lib.exists() && rest != ["lib.rs"] {
                return modules(name, src.join("main.rs"), false, rest);
            }
            modules(name, lib, true, rest)
        }
        _ => alone,
    }
}

/// The folder of the Cargo package of a file. A file outside a package is its own package.
#[must_use]
pub fn package_dir(file: &Path) -> PathBuf {
    crate_dir(file).unwrap_or_else(|| file.to_path_buf())
}

/// The root of a file: the nearest folder with `.git`, or the outermost one with `Cargo.toml`.
#[must_use]
pub fn root_of(file: &Path) -> PathBuf {
    let mut cargo = None;
    for dir in file.ancestors().skip(1) {
        if dir.join(".git").exists() {
            return dir.to_path_buf();
        }
        if dir.join("Cargo.toml").exists() {
            cargo = Some(dir.to_path_buf());
        }
    }
    cargo.unwrap_or_else(|| file.parent().unwrap_or(file).to_path_buf())
}

/// A file of `tests/`, `examples/`, `benches/` or `src/bin/` that is a crate root.
fn alone_root(file: &Path) -> Layout {
    modules(stem(file), file.to_path_buf(), false, &[])
}

/// The folder of the crate of a file: the nearest `Cargo.toml`, or the parent of a `src` folder.
fn crate_dir(file: &Path) -> Option<PathBuf> {
    for dir in file.ancestors().skip(1) {
        if dir.join("Cargo.toml").is_file() {
            return Some(dir.to_path_buf());
        }
    }
    for dir in file.ancestors().skip(1) {
        if dir.file_name().is_some_and(|name| name == "src") {
            return dir.parent().map(Path::to_path_buf);
        }
    }
    None
}

/// The name of the library in `Cargo.toml`: `[lib] name` first, then `[package] name`.
fn crate_name(dir: &Path) -> Option<String> {
    let manifest = fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let mut section = "";
    let mut package = None;
    let mut lib = None;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            section = line;
            continue;
        }
        let value = match toml_string(line, "name") {
            None => continue,
            Some(value) => value,
        };
        match section {
            "[lib]" => lib = Some(value),
            "[package]" => package = Some(value),
            _ => {}
        }
    }
    lib.or(package).map(|name| name.replace('-', "_"))
}

fn find_registry_crate(registries: &[PathBuf], name: &str, version: &str) -> Option<PathBuf> {
    registries
        .iter()
        .map(|registry| registry.join(format!("{name}-{version}")))
        .find(|dir| dir.join("src").is_dir())
}

/// The module path of the remaining parts of a file path.
fn modules(name: String, crate_root: PathBuf, lib: bool, rest: &[String]) -> Layout {
    let mut module_path: Vec<String> = rest.iter().map(|part| strip_rs(part)).collect();
    let last = module_path.last().map(String::as_str);
    if matches!(last, Some("lib" | "main" | "mod")) {
        module_path.pop();
    }
    Layout {
        crate_name: name,
        crate_root,
        lib,
        module_path,
    }
}

/// The packages of one `Cargo.lock`, found in the registry folders.
fn read_lock(lock: &str, registries: &[PathBuf], result: &mut HashMap<String, PathBuf>) {
    let mut name: Option<String> = None;
    let mut version: Option<String> = None;
    for line in lock.lines().chain(std::iter::once("[[package]]")) {
        let line = line.trim();
        if line == "[[package]]" {
            if let (Some(n), Some(v)) = (name.take(), version.take())
                && let Some(dir) = find_registry_crate(registries, &n, &v)
            {
                result.insert(crate_name(&dir).unwrap_or(n.replace('-', "_")), dir);
            }
            continue;
        }
        if let Some(value) = toml_string(line, "name") {
            name = Some(value);
        }
        if let Some(value) = toml_string(line, "version") {
            version = Some(value);
        }
    }
}

/// The renamed dependencies of a `Cargo.toml`: `gtk = { package = "gtk4" }` gives `gtk`,
/// `gtk4`. The `[dependencies.gtk]` form works too.
fn read_renames(manifest: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut section_alias: Option<String> = None;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            section_alias = line
                .trim_matches(['[', ']'])
                .rsplit_once("dependencies.")
                .map(|(_, alias)| alias.to_string());
            continue;
        }
        if let (Some(alias), Some(package)) = (&section_alias, toml_string(line, "package")) {
            found.push((alias.replace('-', "_"), package));
            continue;
        }
        let (alias, rest) = match line.split_once('=') {
            None => continue,
            Some(parts) => parts,
        };
        let at = match rest.find("package") {
            None => continue,
            Some(at) => at,
        };
        if let Some(package) = toml_string(&rest[at..], "package") {
            found.push((alias.trim().replace('-', "_"), package));
        }
    }
    found
}

/// The source folders of the Cargo registry: `$CARGO_HOME/registry/src/*`.
fn registry_folders() -> Vec<PathBuf> {
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")));
    let entries = match home.map(|home| fs::read_dir(home.join("registry").join("src"))) {
        Some(Ok(entries)) => entries,
        Some(Err(_)) | None => return Vec::new(),
    };
    entries.flatten().map(|entry| entry.path()).collect()
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map_or_default(|stem| stem.to_string_lossy().replace('-', "_"))
}

fn strip_rs(part: &str) -> String {
    part.strip_suffix(".rs").unwrap_or(part).to_string()
}

/// The value of `key = "value"` on one line of TOML.
fn toml_string(line: &str, key: &str) -> Option<String> {
    let rest = line.strip_prefix(key)?.trim_start().strip_prefix('=')?;
    let value = rest.trim().strip_prefix('"')?;
    Some(value.split('"').next()?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_of_files_without_manifest() {
        let lib = layout(Path::new("/r/src/lib.rs"));
        assert_eq!(lib.module_path, Vec::<String>::new());
        assert!(lib.lib);
        let tcp = layout(Path::new("/r/src/net/tcp.rs"));
        assert_eq!(tcp.module_path, ["net", "tcp"]);
        let net = layout(Path::new("/r/src/net/mod.rs"));
        assert_eq!(net.module_path, ["net"]);
        let other = layout(Path::new("/r/src2/b.rs"));
        assert_eq!(other.crate_root, Path::new("/r/src2/b.rs"));
    }

    #[test]
    fn renames_in_both_forms() {
        let manifest = "[dependencies]\ngtk = { version = \"0.11\", package = \"gtk4\" }\nserde = \"1\"\n[dependencies.adw]\npackage = \"libadwaita\"\n";
        assert_eq!(
            read_renames(manifest),
            [
                ("gtk".to_string(), "gtk4".to_string()),
                ("adw".to_string(), "libadwaita".to_string())
            ]
        );
    }

    #[test]
    fn toml_string_reads_a_value() {
        assert_eq!(
            toml_string(r#"name = "a-b""#, "name"),
            Some("a-b".to_string())
        );
        assert_eq!(toml_string(r#"names = "x""#, "name"), None);
    }
}
