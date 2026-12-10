//! The cases of the tests: files with markers, written in a temporary root.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use lsp_server::{Connection, Message, Notification, Request, RequestId};
use serde_json::Value;
use zed_lite_lsp::query;
use zed_lite_lsp::world::World;

/// The files of a case, without the markers, and the place of each marker.
pub struct Case {
    pub def: Option<Mark>,
    pub files: Vec<(PathBuf, String)>,
    pub reference: Option<Mark>,
}

/// A temporary root with the files of a case, and its index.
pub struct Fixture {
    pub case: Case,
    pub root: tempfile::TempDir,
    pub world: World,
}

impl Fixture {
    pub fn new(source: &str) -> Fixture {
        let case = parse_case(source);
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join(".git")).unwrap();
        for (path, text) in &case.files {
            let full = root.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        }
        let mut world = World::default();
        world.add_root(root.path());
        Fixture { case, root, world }
    }

    pub fn path(&self, relative: &Path) -> PathBuf {
        self.root.path().join(relative)
    }

    /// The text of a file after the edits of a rename at `<ref>`.
    pub fn renamed(&self, new_name: &str) -> Vec<(PathBuf, String)> {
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
            locs.sort_by_key(|loc| std::cmp::Reverse(loc.start));
            for loc in locs {
                text.replace_range(loc.start as usize..loc.end as usize, new_name);
            }
            result.push((path.clone(), text));
        }
        result
    }

    /// The usages at `<ref>`, as `file:text of the line` without the declaration.
    pub fn usages(&self) -> Vec<String> {
        let reference = self.case.reference.as_ref().unwrap();
        let found = query::references(
            &self.world,
            &self.path(&reference.path),
            reference.offset,
            false,
        );
        found
            .iter()
            .map(|loc| {
                let name = loc.path.file_name().unwrap().to_string_lossy();
                format!("{name}:{}", loc.start)
            })
            .collect()
    }
}

/// A marker in a file of a case.
pub struct Mark {
    pub offset: usize,
    pub path: PathBuf,
}

/// A project with a registry: `files` are `(path, text)`, from the temporary folder.
pub struct Project {
    pub dir: tempfile::TempDir,
    pub world: World,
}

impl Project {
    /// The targets of the name at the end of `needle` in a file, as `folder/file:line`.
    pub fn definition(&self, file: &str, needle: &str) -> Vec<String> {
        let path = self.path(file);
        let text = fs::read_to_string(&path).unwrap();
        let offset = text.find(needle).unwrap() + needle.len() - 1;
        query::definition(&self.world, &path, offset)
            .iter()
            .map(|loc| {
                let relative = loc.path.strip_prefix(self.dir.path()).unwrap();
                let parts: Vec<_> = relative.iter().map(|p| p.to_string_lossy()).collect();
                parts[parts.len() - 3..].join("/")
            })
            .collect()
    }

    pub fn new(files: &[(&str, &str)]) -> Project {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let full = dir.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        }
        fs::create_dir_all(dir.path().join("project/.git")).unwrap();
        let mut world = World {
            registries: vec![dir.path().join("registry/index")],
            ..World::default()
        };
        world.add_root(&dir.path().join("project"));
        Project { dir, world }
    }

    pub fn path(&self, file: &str) -> PathBuf {
        self.dir.path().join(file)
    }
}

/// The targets of the name at the end of `needle` in a file, as `file:name`.
pub fn definition(fixture: &Fixture, file: &str, needle: &str) -> Vec<String> {
    let path = fixture.path(Path::new(file));
    let text = std::fs::read_to_string(&path).unwrap();
    let offset = text.find(needle).unwrap() + needle.len() - 1;
    query::definition(&fixture.world, &path, offset)
        .iter()
        .map(|loc| {
            let target = std::fs::read_to_string(&loc.path).unwrap();
            let name = loc.path.file_name().unwrap().to_string_lossy();
            format!("{name}:{}", &target[loc.start as usize..loc.end as usize])
        })
        .collect()
}

/// Sends a notification.
pub fn notify(client: &Connection, method: &str, params: Value) {
    let notification = Notification::new(method.to_string(), params);
    client
        .sender
        .send(Message::Notification(notification))
        .unwrap();
}

pub fn parse_case(source: &str) -> Case {
    let mut case = Case {
        def: None,
        files: Vec::new(),
        reference: None,
    };
    let mut current: Option<(PathBuf, String)> = None;
    for line in source.lines() {
        if let Some(path) = line.strip_prefix("//- ") {
            case.files.extend(current.take());
            current = Some((PathBuf::from(path.trim()), String::new()));
            continue;
        }
        let (path, text) =
            current.get_or_insert_with(|| (PathBuf::from("src/lib.rs"), String::new()));
        let mut rest = line;
        while let Some(at) = rest.find(['<']) {
            text.push_str(&rest[..at]);
            let tail = &rest[at..];
            let marker = ["<ref>", "<def>"]
                .into_iter()
                .find(|marker| tail.starts_with(marker));
            let marker = match marker {
                None => {
                    text.push('<');
                    rest = &tail[1..];
                    continue;
                }
                Some(marker) => marker,
            };
            let mark = Mark {
                offset: text.len(),
                path: path.clone(),
            };
            match marker {
                "<def>" => case.def = Some(mark),
                _ => case.reference = Some(mark),
            }
            rest = &tail[marker.len()..];
        }
        text.push_str(rest);
        text.push('\n');
    }
    case.files.extend(current);
    case
}

/// Sends a request, then waits for its response. It skips the requests of the server.
pub fn request(client: &Connection, id: i32, method: &str, params: Value) -> Value {
    let request = Request::new(RequestId::from(id), method.to_string(), params);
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
pub fn run_case(source: &str) -> Result<(), String> {
    let fixture = Fixture::new(source);
    let root = &fixture.root;
    let reference = fixture.case.reference.as_ref().ok_or("no <ref> marker")?;
    let found = query::definition(
        &fixture.world,
        &root.path().join(&reference.path),
        reference.offset,
    );
    let found: Vec<(PathBuf, usize)> = found
        .iter()
        .map(|loc| {
            (
                loc.path.strip_prefix(root.path()).unwrap().to_path_buf(),
                loc.start as usize,
            )
        })
        .collect();
    let expected: Vec<(PathBuf, usize)> = fixture
        .case
        .def
        .as_ref()
        .map(|def| (def.path.clone(), def.offset))
        .into_iter()
        .collect();
    if found == expected {
        return Ok(());
    }
    Err(format!("expected {expected:?}, found {found:?}"))
}

/// The text of a file of a case.
pub fn text_of(files: &[(PathBuf, String)], path: &str) -> String {
    files
        .iter()
        .find(|(file, _)| file == &PathBuf::from(path))
        .map(|(_, text)| text.trim_end().to_string())
        .unwrap()
}
