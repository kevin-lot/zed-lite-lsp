//! The LSP loop over stdio. One thread handles the messages in order.

use std::collections::HashMap;
use std::error::Error;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Instant;

use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidChangeWatchedFiles, DidCloseTextDocument, DidOpenTextDocument,
    Notification as _,
};
use lsp_types::request::{
    GotoDefinition, PrepareRenameRequest, References, RegisterCapability, Rename, Request as _,
};
use lsp_types::{
    DidChangeTextDocumentParams, DidChangeWatchedFilesParams,
    DidChangeWatchedFilesRegistrationOptions, DidCloseTextDocumentParams,
    DidOpenTextDocumentParams, FileSystemWatcher, GlobPattern, GotoDefinitionParams,
    GotoDefinitionResponse, InitializeParams, Location, OneOf, PositionEncodingKind, Range,
    ReferenceParams, Registration, RegistrationParams, RenameOptions, RenameParams,
    ServerCapabilities, TextDocumentPositionParams, TextDocumentSyncCapability,
    TextDocumentSyncKind, TextEdit, Uri, WorkspaceEdit,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::line_index::LineIndex;
use crate::query::{self, Loc};
use crate::world::World;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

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
            GotoDefinition::METHOD => params(request).map(|p| self.definition(&p)).and_then(json),
            PrepareRenameRequest::METHOD => params(request)
                .map(|p| self.prepare_rename(&p))
                .and_then(json),
            References::METHOD => params(request).map(|p| self.references(&p)).and_then(json),
            Rename::METHOD => match params(request).map(|p| self.rename(&p)) {
                Ok(Ok(edit)) => json(edit),
                Ok(Err(message)) => return error(id, ErrorCode::RequestFailed, message),
                Err(message) => Err(message),
            },
            _ => {
                return error(
                    id,
                    ErrorCode::MethodNotFound,
                    format!("unknown method {}", request.method),
                );
            }
        };
        match result {
            Err(message) => error(id, ErrorCode::InvalidParams, message),
            Ok(value) => Response::new_ok(id, value),
        }
    }

    fn definition(&self, params: &GotoDefinitionParams) -> Option<GotoDefinitionResponse> {
        let (path, offset) = self.offset(&params.text_document_position_params)?;
        let locations = self.locations(query::definition(&self.world, &path, offset));
        Some(GotoDefinitionResponse::Array(locations))
    }

    /// Converts byte ranges to LSP locations. Each file is read once.
    fn locations(&self, locs: Vec<Loc>) -> Vec<Location> {
        let mut texts: HashMap<PathBuf, Option<(String, LineIndex)>> = HashMap::new();
        locs.into_iter()
            .filter_map(|loc| {
                let entry = texts.entry(loc.path.clone()).or_insert_with(|| {
                    let text = self.world.text(&loc.path)?;
                    let index = LineIndex::new(&text, self.utf8);
                    Some((text, index))
                });
                let (text, index) = entry.as_ref()?;
                Some(Location {
                    range: Range {
                        end: index.position(text, loc.end as usize),
                        start: index.position(text, loc.start as usize),
                    },
                    uri: path_to_uri(&loc.path)?,
                })
            })
            .collect()
    }

    fn notify(&mut self, notification: Notification) {
        match notification.method.as_str() {
            DidChangeTextDocument::METHOD => {
                if let Ok(p) = notification
                    .extract::<DidChangeTextDocumentParams>(DidChangeTextDocument::METHOD)
                {
                    let text = p
                        .content_changes
                        .into_iter()
                        .last()
                        .map(|change| change.text);
                    if let (Some(path), Some(text)) = (uri_to_path(&p.text_document.uri), text) {
                        self.world.open(&path, text);
                    }
                }
            }
            DidChangeWatchedFiles::METHOD => {
                if let Ok(p) = notification
                    .extract::<DidChangeWatchedFilesParams>(DidChangeWatchedFiles::METHOD)
                {
                    for change in p.changes {
                        let path = match uri_to_path(&change.uri) {
                            None => continue,
                            Some(path) => path,
                        };
                        match path.file_name().and_then(|name| name.to_str()) {
                            Some("Cargo.lock" | "Cargo.toml") => {
                                self.world.reload_dependencies(&path);
                            }
                            _ => self.world.reload(&path),
                        }
                    }
                }
            }
            DidCloseTextDocument::METHOD => {
                if let Ok(p) =
                    notification.extract::<DidCloseTextDocumentParams>(DidCloseTextDocument::METHOD)
                    && let Some(path) = uri_to_path(&p.text_document.uri)
                {
                    self.world.close(&path);
                }
            }
            DidOpenTextDocument::METHOD => {
                if let Ok(p) =
                    notification.extract::<DidOpenTextDocumentParams>(DidOpenTextDocument::METHOD)
                    && let Some(path) = uri_to_path(&p.text_document.uri)
                {
                    self.world.open(&path, p.text_document.text);
                }
            }
            _ => {}
        }
    }

    /// The file and the byte offset of a position.
    fn offset(&self, params: &TextDocumentPositionParams) -> Option<(PathBuf, usize)> {
        let path = uri_to_path(&params.text_document.uri)?;
        let text = self.world.text(&path)?;
        let offset = LineIndex::new(&text, self.utf8).offset(&text, params.position)?;
        Some((path, offset))
    }

    fn prepare_rename(&self, params: &TextDocumentPositionParams) -> Option<Range> {
        let (path, offset) = self.offset(params)?;
        let loc = query::prepare_rename(&self.world, &path, offset)?;
        self.locations(vec![loc])
            .into_iter()
            .next()
            .map(|location| location.range)
    }

    fn references(&self, params: &ReferenceParams) -> Option<Vec<Location>> {
        let (path, offset) = self.offset(&params.text_document_position)?;
        let include = params.context.include_declaration;
        Some(self.locations(query::references(&self.world, &path, offset, include)))
    }

    fn rename(&self, params: &RenameParams) -> std::result::Result<WorkspaceEdit, String> {
        let (path, offset) = self
            .offset(&params.text_document_position)
            .ok_or("the position is not in an indexed file")?;
        let edits = query::rename(&self.world, &path, offset, &params.new_name)?;
        // `WorkspaceEdit` asks for a map by `Uri`, and the server never changes a key.
        #[allow(clippy::mutable_key_type)]
        let mut changes = HashMap::new();
        // One call: `locations` reads each file once.
        for location in self.locations(edits.into_values().flatten().collect()) {
            let edit = TextEdit {
                new_text: params.new_name.clone(),
                range: location.range,
            };
            changes
                .entry(location.uri)
                .or_insert_with(Vec::new)
                .push(edit);
        }
        Ok(WorkspaceEdit {
            changes: Some(changes),
            ..WorkspaceEdit::default()
        })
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
        let _ = write!(text, "%{byte:02X}");
    }
    Uri::from_str(&text).ok()
}

/// Runs the server until the client sends `exit`.
pub fn run() -> Result<()> {
    let (connection, io_threads) = Connection::stdio();
    serve(&connection)?;
    drop(connection);
    io_threads.join()?;
    Ok(())
}

/// Serves one client on a connection. The tests use an in-memory connection.
pub fn serve(connection: &Connection) -> Result<()> {
    let (id, params) = connection.initialize_start()?;
    let params: InitializeParams = serde_json::from_value(params)?;
    let utf8 = params
        .capabilities
        .general
        .as_ref()
        .and_then(|general| general.position_encodings.as_ref())
        .is_some_and(|encodings| encodings.contains(&PositionEncodingKind::UTF8));
    let result = serde_json::json!({
        "capabilities": capabilities(utf8),
        "serverInfo": { "name": "zed-lite-lsp", "version": env!("CARGO_PKG_VERSION") },
    });
    let watch = params
        .capabilities
        .workspace
        .as_ref()
        .and_then(|workspace| workspace.did_change_watched_files.as_ref())
        .and_then(|watched| watched.dynamic_registration)
        .unwrap_or(false);
    connection.initialize_finish(id, result)?;
    let mut state = State {
        utf8,
        world: World::default(),
    };
    for folder in params.workspace_folders.unwrap_or_default() {
        if let Some(path) = uri_to_path(&folder.uri) {
            let start = Instant::now();
            state.world.add_root(&path);
            eprintln!(
                "zed-lite-lsp: indexed {} in {:?}",
                path.display(),
                start.elapsed()
            );
        }
    }
    if watch {
        register_watcher(connection)?;
    }
    for message in &connection.receiver {
        match message {
            Message::Notification(notification) => state.notify(notification),
            Message::Request(request) => {
                if connection.handle_shutdown(&request)? {
                    return Ok(());
                }
                connection
                    .sender
                    .send(Message::Response(state.answer(request)))?;
            }
            Message::Response(_) => {}
        }
    }
    Ok(())
}

/// The path of a file URI.
pub fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    let text = uri.as_str().strip_prefix("file://")?;
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes
            .get(at + 1..at + 3)
            .and_then(|hex| std::str::from_utf8(hex).ok());
        let value = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match (bytes[at], value) {
            (b'%', Some(value)) => {
                decoded.push(value);
                at += 3;
            }
            (byte, _) => {
                decoded.push(byte);
                at += 1;
            }
        }
    }
    Some(PathBuf::from(String::from_utf8(decoded).ok()?))
}

fn capabilities(utf8: bool) -> ServerCapabilities {
    ServerCapabilities {
        definition_provider: Some(OneOf::Left(true)),
        position_encoding: Some(encoding(utf8)),
        references_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: lsp_types::WorkDoneProgressOptions::default(),
        })),
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        ..ServerCapabilities::default()
    }
}

fn encoding(utf8: bool) -> PositionEncodingKind {
    if utf8 {
        return PositionEncodingKind::UTF8;
    }
    PositionEncodingKind::UTF16
}

fn error(id: RequestId, code: ErrorCode, message: String) -> Response {
    Response::new_err(id, code as i32, message)
}

fn json<T: Serialize>(value: T) -> std::result::Result<serde_json::Value, String> {
    serde_json::to_value(value).map_err(|err| err.to_string())
}

fn params<T: DeserializeOwned>(request: Request) -> std::result::Result<T, String> {
    serde_json::from_value(request.params).map_err(|err| err.to_string())
}

/// Asks the client to tell the server about the Rust and Cargo files that change on disk.
fn register_watcher(connection: &Connection) -> Result<()> {
    let watchers = ["**/*.rs", "**/Cargo.lock", "**/Cargo.toml"]
        .map(|glob| FileSystemWatcher {
            glob_pattern: GlobPattern::String(glob.to_string()),
            kind: None,
        })
        .to_vec();
    let options = DidChangeWatchedFilesRegistrationOptions { watchers };
    let params = RegistrationParams {
        registrations: vec![Registration {
            id: "zed-lite-lsp-watcher".to_string(),
            method: DidChangeWatchedFiles::METHOD.to_string(),
            register_options: Some(serde_json::to_value(options)?),
        }],
    };
    let request = Request::new(
        RequestId::from("register-watcher".to_string()),
        RegisterCapability::METHOD.to_string(),
        params,
    );
    connection.sender.send(Message::Request(request))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_round_trip_keeps_special_characters() {
        let path = Path::new("/tmp/a b/é#.rs");
        let uri = path_to_uri(path).unwrap();
        assert_eq!(uri.as_str(), "file:///tmp/a%20b/%C3%A9%23.rs");
        assert_eq!(uri_to_path(&uri).unwrap(), path);
    }
}
