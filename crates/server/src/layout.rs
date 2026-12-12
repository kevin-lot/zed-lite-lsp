//! Where a file belongs: its root, its crate and its module path.

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::iter;
use std::path::{Path, PathBuf};

/// A dependency of a root: the folder of its package and the name of its library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dep {
    pub dir: PathBuf,
    /// The name of the library crate, as a path uses it.
    pub lib: String,
}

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

/// A package of a `Cargo.lock`.
#[derive(Default)]
struct LockPackage {
    /// The entries of `dependencies`: `name` or `name version`.
    dependencies: Vec<String>,
    name: String,
    /// True for a package of a registry. The packages of the workspace have no source.
    registry: bool,
    version: String,
}

/// The values of a `Cargo.toml` that the layout needs.
#[derive(Default)]
struct Manifest {
    lib_name: Option<String>,
    lib_path: Option<String>,
    package_name: Option<String>,
}

impl Manifest {
    /// The name of the library, as a path uses it.
    fn crate_name(&self) -> Option<String> {
        return self
            .lib_name
            .clone()
            .or_else(|| return self.package_name.clone())
            .map(|name| return name.replace('-', "_"));
    }

    /// The manifest of a package folder. A missing file gives no values.
    fn read(dir: &Path) -> Self {
        let mut manifest = Self::default();
        let text = match fs::read_to_string(dir.join("Cargo.toml")) {
            Err(_) => return manifest,
            Ok(text) => text,
        };
        let mut section = "";
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                section = line;
                continue;
            }
            match section {
                "[lib]" => {
                    manifest.lib_name = manifest
                        .lib_name
                        .or_else(|| return toml_string(line, "name"));
                    manifest.lib_path = manifest
                        .lib_path
                        .or_else(|| return toml_string(line, "path"));
                }
                "[package]" => {
                    manifest.package_name = manifest
                        .package_name
                        .or_else(|| return toml_string(line, "name"));
                }
                _ => {}
            }
        }
        return manifest;
    }
}

/// The crates of the `Cargo.lock` files of a root, by the name that a path uses.
///
/// A root can have more than one Cargo workspace. When a lock has two versions of a crate, the
/// version that a package of the root uses wins, then the highest version.
#[must_use]
pub fn dependencies(root: &Path, registries: &[PathBuf]) -> BTreeMap<String, Dep> {
    let files = ignore::WalkBuilder::new(root)
        .filter_entry(|entry| return entry.file_name() != "target")
        .build()
        .flatten()
        .filter(|entry| {
            return entry.file_name() == "Cargo.lock" || entry.file_name() == "Cargo.toml";
        })
        .map(ignore::DirEntry::into_path);
    let mut packages = Vec::new();
    let mut renames = Vec::new();
    for file in files {
        let text = match fs::read_to_string(&file) {
            Err(_) => continue,
            Ok(text) => text,
        };
        match file.file_name().and_then(|name| return name.to_str()) {
            Some("Cargo.lock") => packages.extend(read_lock(&text)),
            _ => renames.extend(read_renames(&text)),
        }
    }
    let used: Vec<(String, String)> = packages
        .iter()
        .filter(|package| return !package.registry)
        .flat_map(|package| return package.dependencies.iter())
        .filter_map(|entry| {
            let mut words = entry.split_whitespace();
            return words
                .next()
                .zip(words.next())
                .map(|(name, version)| return (name.to_owned(), version.to_owned()));
        })
        .collect();
    // Only the versions with sources on disk: a missing version must not hide another one.
    let mut chosen: BTreeMap<String, (&LockPackage, PathBuf)> = BTreeMap::new();
    for package in packages.iter().filter(|package| return package.registry) {
        let dir = registries
            .iter()
            .map(|registry| return registry.join(format!("{}-{}", package.name, package.version)))
            .find(|dir| return dir.join("Cargo.toml").is_file());
        let dir = match dir {
            None => continue,
            Some(dir) => dir,
        };
        let is_used = used.contains(&(package.name.clone(), package.version.clone()));
        let better = chosen.get(&package.name).is_none_or(|(old, _)| {
            let old_used = used.contains(&(old.name.clone(), old.version.clone()));
            return (is_used, version_key(&package.version))
                > (old_used, version_key(&old.version));
        });
        if better {
            chosen.insert(package.name.clone(), (package, dir));
        }
    }
    let mut by_package = HashMap::new();
    let mut result = BTreeMap::new();
    for (name, (_, dir)) in chosen {
        let lib = crate_name(&dir).unwrap_or_else(|| return name.replace('-', "_"));
        let dep = Dep { dir, lib };
        by_package.insert(name.replace('-', "_"), dep.clone());
        result.insert(dep.lib.clone(), dep);
    }
    for (alias, package) in renames {
        match by_package.get(&package.replace('-', "_")) {
            None => {}
            Some(dep) => {
                result.entry(alias).or_insert_with(|| return dep.clone());
            }
        }
    }
    return result;
}

/// The layout of a file. A file outside a crate is its own crate root.
#[must_use]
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
        .map(|part| return part.to_string_lossy().into_owned())
        .collect();
    // One read of the manifest for each file.
    let manifest = Manifest::read(&dir);
    let name = manifest.crate_name().unwrap_or_else(|| return stem(&dir));
    let default_lib = dir.join("src").join("lib.rs");
    let lib_path = manifest.lib_path.map(|path| return dir.join(path));
    match lib_path.filter(|lib| return *lib != default_lib) {
        None => {}
        Some(lib) => {
            match lib
                .parent()
                .and_then(|base| return file.strip_prefix(base).ok())
            {
                Some(rest)
                    if !is_target_folder(&parts)
                        && !parts.starts_with(&["src".to_owned(), "bin".to_owned()])
                        && parts != ["src", "main.rs"] =>
                {
                    let rest: Vec<String> = rest
                        .iter()
                        .map(|part| return part.to_string_lossy().into_owned())
                        .collect();
                    return modules(name, lib, true, &rest);
                }
                None | Some(_) => {}
            }
        }
    }
    let (folder, rest) = match parts.split_first() {
        None => return alone,
        Some(split) => split,
    };
    match folder.as_str() {
        "benches" | "examples" | "tests" => {
            if rest.len() == 1 {
                return alone_root(file);
            }
            let root = dir.join(folder).join("main.rs");
            return modules(name, root, false, rest);
        }
        "src" => return source_layout(file, &dir.join("src"), name, rest),
        _ => return alone,
    }
}

/// The folder of the library of a package: the folder of `[lib] path`, or `src`.
#[must_use]
pub fn library_dir(dir: &Path) -> PathBuf {
    return lib_path(dir)
        .and_then(|lib| return lib.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| return dir.join("src"));
}

/// The folder of the Cargo package of a file. A file outside a package is its own package.
#[must_use]
pub fn package_dir(file: &Path) -> PathBuf {
    return crate_dir(file).unwrap_or_else(|| return file.to_path_buf());
}

/// The source folders of the Cargo registry: `$CARGO_HOME/registry/src/*`.
#[must_use]
pub fn registry_folders() -> Vec<PathBuf> {
    let home = env::var_os("CARGO_HOME").map(PathBuf::from).or_else(|| {
        return env::var_os("HOME").map(|home| return PathBuf::from(home).join(".cargo"));
    });
    let entries = match home.map(|home| return fs::read_dir(home.join("registry").join("src"))) {
        Some(Ok(entries)) => entries,
        Some(Err(_)) | None => return Vec::new(),
    };
    return entries.flatten().map(|entry| return entry.path()).collect();
}

/// The root of a file: the nearest folder with `.git`, or the outermost one with `Cargo.toml`,
/// or else the file itself.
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
    // A file outside a project is a root alone: its folder can be large (the home folder).
    return cargo.unwrap_or_else(|| return file.to_path_buf());
}

/// A file of `tests/`, `examples/`, `benches/` or `src/bin/` that is a crate root.
fn alone_root(file: &Path) -> Layout {
    return modules(stem(file), file.to_path_buf(), false, &[]);
}

/// The folder of the crate of a file: the nearest `Cargo.toml`, or the parent of a `src` folder.
fn crate_dir(file: &Path) -> Option<PathBuf> {
    for dir in file.ancestors().skip(1) {
        if dir.join("Cargo.toml").is_file() {
            return Some(dir.to_path_buf());
        }
    }
    for dir in file.ancestors().skip(1) {
        if dir.file_name().is_some_and(|name| return name == "src") {
            return dir.parent().map(Path::to_path_buf);
        }
    }
    return None;
}

/// The name of the library in `Cargo.toml`: `[lib] name` first, then `[package] name`.
fn crate_name(dir: &Path) -> Option<String> {
    return Manifest::read(dir).crate_name();
}

/// True for the parts of a path in `tests/`, `examples/`, `benches/` or `build.rs` of a package.
fn is_target_folder(parts: &[String]) -> bool {
    return matches!(
        parts.first().map(String::as_str),
        Some("benches" | "build.rs" | "examples" | "tests")
    );
}

/// The file of `[lib] path` in the `Cargo.toml` of a package, when it is given.
fn lib_path(dir: &Path) -> Option<PathBuf> {
    return Manifest::read(dir)
        .lib_path
        .map(|path| return dir.join(path));
}

/// The module path of the remaining parts of a file path.
fn modules(name: String, crate_root: PathBuf, lib: bool, rest: &[String]) -> Layout {
    let mut module_path: Vec<String> = rest.iter().map(|part| return strip_rs(part)).collect();
    let last = module_path.last().map(String::as_str);
    if matches!(last, Some("lib" | "main" | "mod")) {
        module_path.pop();
    }
    return Layout {
        crate_name: name,
        crate_root,
        lib,
        module_path,
    };
}

/// The packages of one `Cargo.lock`.
fn read_lock(lock: &str) -> Vec<LockPackage> {
    let mut found = Vec::new();
    let mut current: Option<LockPackage> = None;
    let mut in_dependencies = false;
    for line in lock.lines().chain(iter::once("[[package]]")) {
        let line = line.trim();
        if line.starts_with('[') && !in_dependencies {
            found.extend(current.take());
            if line == "[[package]]" {
                current = Some(LockPackage::default());
            }
            continue;
        }
        let package = match current.as_mut() {
            None => continue,
            Some(package) => package,
        };
        if in_dependencies || line.starts_with("dependencies") {
            let list = line
                .trim_start_matches("dependencies")
                .trim_start_matches([' ', '=']);
            in_dependencies = !list.ends_with(']');
            let entries = list.trim_matches(['[', ']', ',']).split(',');
            package.dependencies.extend(
                entries
                    .map(|entry| return entry.trim().trim_matches('"').to_owned())
                    .filter(|entry| return !entry.is_empty()),
            );
            continue;
        }
        match toml_string(line, "name") {
            None => {}
            Some(value) => {
                package.name = value;
            }
        }
        match toml_string(line, "version") {
            None => {}
            Some(value) => {
                package.version = value;
            }
        }
        match toml_string(line, "source") {
            None => {}
            Some(value) => {
                package.registry = value.starts_with("registry+") || value.starts_with("sparse+");
            }
        }
    }
    return found;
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
                .map(|(_, alias)| return alias.to_owned());
            continue;
        }
        match (&section_alias, toml_string(line, "package")) {
            (None, _) | (_, None) => {}
            (Some(alias), Some(package)) => {
                found.push((alias.replace('-', "_"), package));
                continue;
            }
        }
        let (alias, rest) = match line.split_once('=') {
            None => continue,
            Some(parts) => parts,
        };
        let package = rest
            .find("package")
            .and_then(|at| return rest.get(at..))
            .and_then(|entry| return toml_string(entry, "package"));
        match package {
            None => {}
            Some(package) => {
                found.push((alias.trim().replace('-', "_"), package));
            }
        }
    }
    return found;
}

/// The layout of a file in `src`. `rest` is its path from this folder.
fn source_layout(file: &Path, src: &Path, name: String, rest: &[String]) -> Layout {
    match rest {
        [folder, _] if folder == "bin" => return alone_root(file),
        [folder, binary, inner @ ..] if folder == "bin" => {
            let root = src.join("bin").join(binary).join("main.rs");
            return modules(binary.replace('-', "_"), root, false, inner);
        }
        _ => {}
    }
    let lib = src.join("lib.rs");
    if rest == ["main.rs"] || !lib.exists() && rest != ["lib.rs"] {
        return modules(name, src.join("main.rs"), false, rest);
    }
    return modules(name, lib, true, rest);
}

fn stem(path: &Path) -> String {
    return path
        .file_stem()
        .map_or_default(|stem| return stem.to_string_lossy().replace('-', "_"));
}

fn strip_rs(part: &str) -> String {
    return part.strip_suffix(".rs").unwrap_or(part).to_owned();
}

/// The value of `key = "value"` on one line of TOML.
fn toml_string(line: &str, key: &str) -> Option<String> {
    let rest = match line.strip_prefix(key) {
        None => return None,
        Some(rest) => rest,
    };
    let value = match rest.trim_start().strip_prefix('=') {
        None => return None,
        Some(value) => value,
    };
    let quoted = match value.trim().strip_prefix('"') {
        None => return None,
        Some(quoted) => quoted,
    };
    return quoted.split('"').next().map(str::to_owned);
}

/// A version as numbers, to compare two versions: `1.10.0` is higher than `1.9.2`.
fn version_key(version: &str) -> Vec<u64> {
    return version
        .split(['.', '-', '+'])
        .map(|part| return part.parse().unwrap_or(0))
        .collect();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_custom_library_in_src_leaves_main_rs_alone() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"app\"\n[lib]\npath = \"src/core.rs\"\n",
        )
        .unwrap();
        let main = layout(&dir.path().join("src/main.rs"));
        assert!(!main.lib);
        assert_eq!(main.crate_root, dir.path().join("src/main.rs"));
        let core = layout(&dir.path().join("src/core.rs"));
        assert!(core.lib);
        assert_eq!(core.crate_root, dir.path().join("src/core.rs"));
    }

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
                ("gtk".to_owned(), "gtk4".to_owned()),
                ("adw".to_owned(), "libadwaita".to_owned())
            ]
        );
    }

    #[test]
    fn toml_string_reads_a_value() {
        assert_eq!(
            toml_string(r#"name = "a-b""#, "name"),
            Some("a-b".to_owned())
        );
        assert_eq!(toml_string(r#"names = "x""#, "name"), None);
    }
}
