//! The cases of the tests: files with markers, written in a temporary root.

use std::cmp::Reverse;
use std::fs;
use std::path::{Path, PathBuf};

use lsp_server::{Connection, Message, Notification, Request, RequestId};
use serde_json::Value;
use tempfile::TempDir;
use zed_lite_lsp::offset::to_usize;
use zed_lite_lsp::query;
use zed_lite_lsp::world::World;

/// The files of a case, without the markers, and the place of each marker.
pub(crate) struct Case {
    pub def: Option<Mark>,
    pub files: Vec<(PathBuf, String)>,
    pub reference: Option<Mark>,
}

/// A temporary root with the files of a case, and its index.
pub(crate) struct Fixture {
    pub case: Case,
    pub root: TempDir,
    pub world: World,
}

impl Fixture {
    pub(crate) fn new(source: &str) -> Self {
        let case = parse_case(source);
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join(".git")).unwrap();
        for (path, text) in &case.files {
            let full = root.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        }
        let mut world = World::default();
        world.add_root(root.path());
        return Self { case, root, world };
    }

    pub(crate) fn path(&self, relative: &Path) -> PathBuf {
        return self.root.path().join(relative);
    }

    /// The text of a file after the edits of a rename at `<ref>`.
    pub(crate) fn renamed(&self, new_name: &str) -> Vec<(PathBuf, String)> {
        let reference = self.case.reference.as_ref().unwrap();
        let edits = query::rename(
            &self.world,
            &self.path(&reference.path),
            reference.offset,
            new_name,
        )
        .unwrap();
        let mut result = Vec::new();
        for (path, text) in &self.case.files {
            let mut text = text.clone();
            let mut locs = edits.get(&self.path(path)).cloned().unwrap_or_default();
            locs.sort_by_key(|loc| return Reverse(loc.start));
            for loc in locs {
                text.replace_range(to_usize(loc.start)..to_usize(loc.end), new_name);
            }
            result.push((path.clone(), text));
        }
        return result;
    }

    /// The usages at `<ref>`, as `file:text of the line` without the declaration.
    pub(crate) fn usages(&self) -> Vec<String> {
        let reference = self.case.reference.as_ref().unwrap();
        let found = query::references(
            &self.world,
            &self.path(&reference.path),
            reference.offset,
            false,
        );
        return found
            .iter()
            .map(|loc| {
                let name = loc.path.file_name().unwrap().to_string_lossy();
                return format!("{name}:{}", loc.start);
            })
            .collect();
    }
}

/// A marker in a file of a case.
pub(crate) struct Mark {
    pub offset: usize,
    pub path: PathBuf,
}

/// A project with a registry: `files` are `(path, text)`, from the temporary folder.
pub(crate) struct Project {
    pub dir: TempDir,
    pub world: World,
}

impl Project {
    /// The targets of the name at the end of `needle` in a file, as `folder/file:line`.
    pub(crate) fn definition(&self, file: &str, needle: &str) -> Vec<String> {
        let path = self.path(file);
        let text = fs::read_to_string(&path).unwrap();
        let offset = end_of(&text, needle);
        return query::definition(&self.world, &path, offset)
            .iter()
            .map(|loc| {
                let relative = loc.path.strip_prefix(self.dir.path()).unwrap();
                let parts: Vec<_> = relative
                    .iter()
                    .map(|part| return part.to_string_lossy())
                    .collect();
                return parts.last_chunk::<3>().unwrap().join("/");
            })
            .collect();
    }

    pub(crate) fn new(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let full = dir.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        }
        fs::create_dir_all(dir.path().join("project/.git")).unwrap();
        let mut world = World::with_registries(vec![dir.path().join("registry/index")]);
        world.add_root(&dir.path().join("project"));
        return Self { dir, world };
    }

    pub(crate) fn path(&self, file: &str) -> PathBuf {
        return self.dir.path().join(file);
    }
}

/// The targets of the name at the end of `needle` in a file, as `file:name`.
pub(crate) fn definition(fixture: &Fixture, file: &str, needle: &str) -> Vec<String> {
    let path = fixture.path(Path::new(file));
    let text = fs::read_to_string(&path).unwrap();
    let offset = end_of(&text, needle);
    return query::definition(&fixture.world, &path, offset)
        .iter()
        .map(|loc| {
            let target = fs::read_to_string(&loc.path).unwrap();
            let name = loc.path.file_name().unwrap().to_string_lossy();
            let range = to_usize(loc.start)..to_usize(loc.end);
            return format!("{name}:{}", target.get(range).unwrap());
        })
        .collect();
}

/// Sends a notification.
pub(crate) fn notify(client: &Connection, method: &str, params: Value) {
    let notification = Notification::new(method.to_owned(), params);
    client
        .sender
        .send(Message::Notification(notification))
        .unwrap();
}

pub(crate) fn parse_case(source: &str) -> Case {
    let mut case = Case {
        def: None,
        files: Vec::new(),
        reference: None,
    };
    let mut current: Option<(PathBuf, String)> = None;
    for line in source.lines() {
        match line.strip_prefix("//- ") {
            None => {}
            Some(path) => {
                case.files.extend(current.take());
                current = Some((PathBuf::from(path.trim()), String::new()));
                continue;
            }
        }
        let (path, text) =
            current.get_or_insert_with(|| return (PathBuf::from("src/lib.rs"), String::new()));
        let mut rest = line;
        while let Some((before, after)) = rest.split_once('<') {
            text.push_str(before);
            let marker = ["ref>", "def>"].into_iter().find_map(|marker| {
                return after.strip_prefix(marker).map(|tail| return (marker, tail));
            });
            let (marker, tail) = match marker {
                None => {
                    text.push('<');
                    rest = after;
                    continue;
                }
                Some(found) => found,
            };
            let mark = Mark {
                offset: text.len(),
                path: path.clone(),
            };
            match marker {
                "def>" => case.def = Some(mark),
                _ => case.reference = Some(mark),
            }
            rest = tail;
        }
        text.push_str(rest);
        text.push('\n');
    }
    case.files.extend(current);
    return case;
}

/// Sends a request, then waits for its response. It skips the requests of the server.
pub(crate) fn request(client: &Connection, id: i32, method: &str, params: Value) -> Value {
    let request = Request::new(RequestId::from(id), method.to_owned(), params);
    client.sender.send(Message::Request(request)).unwrap();
    loop {
        match client.receiver.recv().unwrap() {
            Message::Response(response) if response.id == RequestId::from(id) => {
                return response.response_result.unwrap();
            }
            Message::Notification(_) | Message::Request(_) | Message::Response(_) => {}
        }
    }
}

/// Writes a case in a temporary root, then checks the definition at `<ref>`.
pub(crate) fn run_case(source: &str) -> Result<(), String> {
    let fixture = Fixture::new(source);
    let root = &fixture.root;
    let reference = match fixture.case.reference.as_ref().ok_or("no <ref> marker") {
        Err(error) => return Err(error.into()),
        Ok(reference) => reference,
    };
    let found = query::definition(
        &fixture.world,
        &root.path().join(&reference.path),
        reference.offset,
    );
    let found: Vec<(PathBuf, usize)> = found
        .iter()
        .map(|loc| {
            return (
                loc.path.strip_prefix(root.path()).unwrap().to_path_buf(),
                to_usize(loc.start),
            );
        })
        .collect();
    let expected: Vec<(PathBuf, usize)> = fixture
        .case
        .def
        .as_ref()
        .map(|def| return (def.path.clone(), def.offset))
        .into_iter()
        .collect();
    if found == expected {
        return Ok(());
    }
    return Err(format!("expected {expected:?}, found {found:?}"));
}

/// The text of a file of a case.
pub(crate) fn text_of(files: &[(PathBuf, String)], path: &str) -> String {
    return files
        .iter()
        .find(|(file, _)| return file == &PathBuf::from(path))
        .map(|(_, text)| return text.trim_end().to_owned())
        .unwrap();
}

/// The offset of the last character of `needle`, an ASCII text.
fn end_of(text: &str, needle: &str) -> usize {
    let (before, _) = text.split_once(needle).unwrap();
    return before.len().strict_add(needle.len()).strict_sub(1);
}
