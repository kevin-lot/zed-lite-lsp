//! The LSP loop over stdio. One thread handles the messages in order.

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::str::{self, FromStr as _};
use std::time::Instant;

use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidChangeWatchedFiles, DidCloseTextDocument, DidOpenTextDocument,
    Notification as NotificationKind,
};
use lsp_types::request::{
    GotoDefinition, PrepareRenameRequest, References, RegisterCapability, Rename, Request as _,
};
use lsp_types::{
    DidChangeWatchedFilesRegistrationOptions, FileSystemWatcher, GlobPattern, GotoDefinitionParams,
    GotoDefinitionResponse, InitializeParams, Location, OneOf, PositionEncodingKind, Range,
    ReferenceParams, Registration, RegistrationParams, RenameOptions, RenameParams,
    ServerCapabilities, TextDocumentPositionParams, TextDocumentSyncCapability,
    TextDocumentSyncKind, TextEdit, Uri, WorkDoneProgressOptions,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::VERSION;
use crate::console::{self, Elapsed};
use crate::line_index::LineIndex;
use crate::offset::to_usize;
use crate::query::{self, Loc};
use crate::world::World;

// `ErrorCode` of `lsp_server` converts to a number only with `as`.
const INVALID_PARAMS: i32 = -32602;
const METHOD_NOT_FOUND: i32 = -32601;
const REQUEST_FAILED: i32 = -32803;

type ServerResult = Result<(), Box<dyn Error + Send + Sync>>;

/// The state of the server between two messages.
struct State {
    /// True when the client counts the columns in bytes.
    utf8: bool,
    world: World,
}

impl State {
    fn answer(&self, request: Request) -> Response {
        let id = request.id.clone();
        let result = match request.method.as_str() {
            GotoDefinition::METHOD => params(request)
                .map(|asked| return self.definition(&asked))
                .and_then(to_json),
            PrepareRenameRequest::METHOD => params(request)
                .map(|asked| return self.prepare_rename(&asked))
                .and_then(to_json),
            References::METHOD => params(request)
                .map(|asked| return self.references(&asked))
                .and_then(to_json),
            Rename::METHOD => match params(request).map(|asked| return self.rename(&asked)) {
                Ok(Ok(edit)) => Ok(edit),
                Ok(Err(message)) => return error(id, REQUEST_FAILED, message),
                Err(message) => Err(message),
            },
            _ => {
                return error(
                    id,
                    METHOD_NOT_FOUND,
                    format!("unknown method {}", request.method),
                );
            }
        };
        match result {
            Err(message) => return error(id, INVALID_PARAMS, message),
            Ok(value) => return Response::new_ok(id, value),
        }
    }

    fn definition(&self, params: &GotoDefinitionParams) -> Option<GotoDefinitionResponse> {
        let (path, offset) = match self.offset(&params.text_document_position_params) {
            None => return None,
            Some(value) => value,
        };
        let locations = self.locations(query::definition(&self.world, &path, offset));
        return Some(GotoDefinitionResponse::Array(locations));
    }

    /// Converts byte ranges to LSP locations. Each file is read once.
    fn locations(&self, locs: Vec<Loc>) -> Vec<Location> {
        let mut texts: HashMap<PathBuf, Option<(String, LineIndex)>> = HashMap::new();
        return locs
            .into_iter()
            .filter_map(|loc| {
                let entry = texts.entry(loc.path.clone()).or_insert_with(|| {
                    let text = match self.world.text(&loc.path) {
                        None => return None,
                        Some(text) => text,
                    };
                    let index = LineIndex::new(&text, self.utf8);
                    return Some((text, index));
                });
                let (text, index) = match entry.as_ref() {
                    None => return None,
                    Some(value) => value,
                };
                let uri = match path_to_uri(&loc.path) {
                    None => return None,
                    Some(uri) => uri,
                };
                return Some(Location {
                    range: Range {
                        end: index.position(text, to_usize(loc.end)),
                        start: index.position(text, to_usize(loc.start)),
                    },
                    uri,
                });
            })
            .collect();
    }

    fn notify(&mut self, notification: Notification) {
        match notification.method.as_str() {
            DidChangeTextDocument::METHOD => match read::<DidChangeTextDocument>(notification) {
                None => {}
                Some(changed) => {
                    let text = changed
                        .content_changes
                        .into_iter()
                        .last()
                        .map(|change| return change.text);
                    match (uri_to_path(&changed.text_document.uri), text) {
                        (None, _) | (_, None) => {}
                        (Some(path), Some(text)) => {
                            self.world.open(&path, text);
                        }
                    }
                }
            },
            DidChangeWatchedFiles::METHOD => {
                for change in read::<DidChangeWatchedFiles>(notification)
                    .map_or_default(|changed| return changed.changes)
                {
                    let path = match uri_to_path(&change.uri) {
                        None => continue,
                        Some(path) => path,
                    };
                    match path.file_name().and_then(|name| return name.to_str()) {
                        Some("Cargo.lock" | "Cargo.toml") => {
                            self.world.reload_dependencies(&path);
                        }
                        _ => self.world.reload(&path),
                    }
                }
            }
            DidCloseTextDocument::METHOD => match read::<DidCloseTextDocument>(notification) {
                None => {}
                Some(document) => match uri_to_path(&document.text_document.uri) {
                    None => {}
                    Some(path) => {
                        self.world.close(&path);
                    }
                },
            },
            DidOpenTextDocument::METHOD => match read::<DidOpenTextDocument>(notification) {
                None => {}
                Some(document) => match uri_to_path(&document.text_document.uri) {
                    None => {}
                    Some(path) => {
                        self.world.open(&path, document.text_document.text);
                    }
                },
            },
            _ => {}
        }
    }

    /// The file and the byte offset of a position.
    fn offset(&self, params: &TextDocumentPositionParams) -> Option<(PathBuf, usize)> {
        let path = match uri_to_path(&params.text_document.uri) {
            None => return None,
            Some(path) => path,
        };
        let text = match self.world.text(&path) {
            None => return None,
            Some(text) => text,
        };
        let offset = match LineIndex::new(&text, self.utf8).offset(&text, params.position) {
            None => return None,
            Some(offset) => offset,
        };
        return Some((path, offset));
    }

    fn prepare_rename(&self, params: &TextDocumentPositionParams) -> Option<Range> {
        let (path, offset) = match self.offset(params) {
            None => return None,
            Some(value) => value,
        };
        let loc = match query::prepare_rename(&self.world, &path, offset) {
            None => return None,
            Some(loc) => loc,
        };
        return self
            .locations(vec![loc])
            .into_iter()
            .next()
            .map(|location| return location.range);
    }

    fn references(&self, params: &ReferenceParams) -> Option<Vec<Location>> {
        let (path, offset) = match self.offset(&params.text_document_position) {
            None => return None,
            Some(value) => value,
        };
        let include = params.context.include_declaration;
        return Some(self.locations(query::references(&self.world, &path, offset, include)));
    }

    fn rename(&self, params: &RenameParams) -> Result<Value, String> {
        let (path, offset) = match self
            .offset(&params.text_document_position)
            .ok_or("the position is not in an indexed file")
        {
            Err(error) => return Err(error.into()),
            Ok(value) => value,
        };
        let edits = match query::rename(&self.world, &path, offset, &params.new_name) {
            Err(error) => return Err(error),
            Ok(edits) => edits,
        };
        // The map of a `WorkspaceEdit`, by the text of the `Uri`: a `Uri` is not a safe key.
        let mut changes: BTreeMap<String, Vec<TextEdit>> = BTreeMap::new();
        // One call: `locations` reads each file once.
        for location in self.locations(edits.into_values().flatten().collect()) {
            let edit = TextEdit {
                new_text: params.new_name.clone(),
                range: location.range,
            };
            changes
                .entry(location.uri.as_str().to_owned())
                .or_default()
                .push(edit);
        }
        return Ok(json!({ "changes": changes }));
    }
}

/// A file URI of a path, with the bytes outside the safe set in percent-encoding.
#[must_use]
pub fn path_to_uri(path: &Path) -> Option<Uri> {
    let mut text = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            text.push(char::from(byte));
            continue;
        }
        if write!(text, "%{byte:02X}").is_err() {
            return None;
        }
    }
    return Uri::from_str(&text).ok();
}

/// Runs the server until the client sends `exit`.
///
/// # Errors
///
/// When the connection with the client fails, or when its first message is not valid.
pub fn run() -> ServerResult {
    let (connection, io_threads) = Connection::stdio();
    match serve(&connection) {
        Err(error) => return Err(error),
        Ok(()) => {}
    }
    drop(connection);
    match io_threads.join() {
        Err(error) => return Err(error.into()),
        Ok(()) => {}
    }
    return Ok(());
}

/// Serves one client on a connection. The tests use an in-memory connection.
///
/// # Errors
///
/// When the connection with the client fails, or when its first message is not valid.
pub fn serve(connection: &Connection) -> ServerResult {
    let (id, params) = match connection.initialize_start() {
        Err(error) => return Err(error.into()),
        Ok(value) => value,
    };
    let params: InitializeParams = match serde_json::from_value(params) {
        Err(error) => return Err(error.into()),
        Ok(params) => params,
    };
    let utf8 = params
        .capabilities
        .general
        .as_ref()
        .and_then(|general| return general.position_encodings.as_ref())
        .is_some_and(|encodings| return encodings.contains(&PositionEncodingKind::UTF8));
    let result = json!({
        "capabilities": capabilities(utf8),
        "serverInfo": { "name": "zed-lite-lsp", "version": VERSION },
    });
    let watch = params
        .capabilities
        .workspace
        .as_ref()
        .and_then(|workspace| return workspace.did_change_watched_files.as_ref())
        .and_then(|watched| return watched.dynamic_registration)
        .unwrap_or(false);
    match connection.initialize_finish(id, result) {
        Err(error) => return Err(error.into()),
        Ok(()) => {}
    }
    let mut state = State {
        utf8,
        world: World::default(),
    };
    for folder in params.workspace_folders.unwrap_or_default() {
        match uri_to_path(&folder.uri) {
            None => {}
            Some(path) => {
                let start = Instant::now();
                state.world.add_root(&path);
                console::error(&format!(
                    "zed-lite-lsp: indexed {} in {}",
                    path.display(),
                    Elapsed(start.elapsed())
                ));
            }
        }
    }
    if watch {
        match register_watcher(connection) {
            Err(error) => return Err(error),
            Ok(()) => {}
        }
    }
    for message in &connection.receiver {
        match message {
            Message::Notification(notification) => state.notify(notification),
            Message::Request(request) => {
                let ended = match connection.handle_shutdown(&request) {
                    Err(error) => return Err(error.into()),
                    Ok(ended) => ended,
                };
                if ended {
                    return Ok(());
                }
                match connection
                    .sender
                    .send(Message::Response(state.answer(request)))
                {
                    Err(error) => return Err(error.into()),
                    Ok(()) => {}
                }
            }
            Message::Response(_) => {}
        }
    }
    return Ok(());
}

/// The path of a file URI.
pub fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    let text = match uri.as_str().strip_prefix("file://") {
        None => return None,
        Some(text) => text,
    };
    let mut decoded = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((byte, tail)) = rest.split_first() {
        let escaped = tail
            .split_at_checked(2)
            .filter(|_| return *byte == b'%')
            .and_then(|(hex, after)| return hex_byte(hex).map(|value| return (value, after)));
        let (value, after) = escaped.unwrap_or((*byte, tail));
        decoded.push(value);
        rest = after;
    }
    return String::from_utf8(decoded).ok().map(PathBuf::from);
}

fn capabilities(utf8: bool) -> ServerCapabilities {
    return ServerCapabilities {
        definition_provider: Some(OneOf::Left(true)),
        position_encoding: Some(encoding(utf8)),
        references_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        })),
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        ..ServerCapabilities::default()
    };
}

const fn encoding(utf8: bool) -> PositionEncodingKind {
    if utf8 {
        return PositionEncodingKind::UTF8;
    }
    return PositionEncodingKind::UTF16;
}

fn error(id: RequestId, code: i32, message: String) -> Response {
    return Response::new_err(id, code, message);
}

/// The byte of two hexadecimal digits.
fn hex_byte(digits: &[u8]) -> Option<u8> {
    // `from_str_radix` also accepts a sign.
    if !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let text = match str::from_utf8(digits) {
        Err(_) => return None,
        Ok(text) => text,
    };
    return u8::from_str_radix(text, 16).ok();
}

fn params<T>(request: Request) -> Result<T, String>
where
    T: DeserializeOwned,
{
    return serde_json::from_value(request.params).map_err(|err| return err.to_string());
}

/// The parameters of a notification. The protocol has no answer to a notification: the reason why
/// the server ignores one goes to the log.
fn read<N>(notification: Notification) -> Option<N::Params>
where
    N: NotificationKind,
{
    match notification.extract(N::METHOD) {
        Err(error) => {
            console::error(&format!("zed-lite-lsp: notification ignored: {error}"));
            return None;
        }
        Ok(params) => return Some(params),
    }
}

/// Asks the client to tell the server about the Rust and Cargo files that change on disk.
fn register_watcher(connection: &Connection) -> ServerResult {
    let watchers = ["**/*.rs", "**/Cargo.lock", "**/Cargo.toml"]
        .map(|glob| {
            return FileSystemWatcher {
                glob_pattern: GlobPattern::String(glob.to_owned()),
                kind: None,
            };
        })
        .to_vec();
    let options = DidChangeWatchedFilesRegistrationOptions { watchers };
    let register_options = match serde_json::to_value(options) {
        Err(error) => return Err(error.into()),
        Ok(register_options) => register_options,
    };
    let params = RegistrationParams {
        registrations: vec![Registration {
            id: "zed-lite-lsp-watcher".to_owned(),
            method: DidChangeWatchedFiles::METHOD.to_owned(),
            register_options: Some(register_options),
        }],
    };
    let request = Request::new(
        RequestId::from("register-watcher".to_owned()),
        RegisterCapability::METHOD.to_owned(),
        params,
    );
    match connection.sender.send(Message::Request(request)) {
        Err(error) => return Err(error.into()),
        Ok(()) => {}
    }
    return Ok(());
}

fn to_json<T>(value: T) -> Result<Value, String>
where
    T: Serialize,
{
    return serde_json::to_value(value).map_err(|err| return err.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invalid_notification_has_no_parameters() {
        let close = |params: Value| {
            let method = DidCloseTextDocument::METHOD.to_owned();
            return read::<DidCloseTextDocument>(Notification { method, params });
        };
        assert!(close(json!({})).is_none());
        assert!(close(json!({ "textDocument": { "uri": "file:///a.rs" } })).is_some());
    }

    #[test]
    fn errors_have_the_codes_of_the_protocol() {
        let state = State {
            utf8: true,
            world: World::with_registries(Vec::new()),
        };
        let code = |method: &str, params: Value| {
            let request = Request::new(RequestId::from(1_i32), method.to_owned(), params);
            return state.answer(request).response_result.unwrap_err().code;
        };
        assert_eq!(code("unknown", Value::Null), -32_601_i32);
        assert_eq!(code(GotoDefinition::METHOD, Value::Null), -32_602_i32);
        let rename = json!({
            "newName": "name",
            "position": { "character": 0_i32, "line": 0_i32 },
            "textDocument": { "uri": "file:///missing.rs" },
        });
        assert_eq!(code(Rename::METHOD, rename), -32_803_i32);
    }

    #[test]
    fn uri_decodes_the_escapes() {
        let uri = Uri::from_str("file:///a%C3%A9b").unwrap();
        assert_eq!(uri_to_path(&uri).unwrap(), Path::new("/a\u{e9}b"));
        assert_eq!(hex_byte(b"C3"), Some(0xC3));
        assert_eq!(hex_byte(b"zz"), None);
        assert_eq!(hex_byte(b"+A"), None);
    }

    #[test]
    fn uri_round_trip_keeps_special_characters() {
        let path = Path::new("/tmp/a b/é#.rs");
        let uri = path_to_uri(path).unwrap();
        assert_eq!(uri.as_str(), "file:///tmp/a%20b/%C3%A9%23.rs");
        assert_eq!(uri_to_path(&uri).unwrap(), path);
    }
}
