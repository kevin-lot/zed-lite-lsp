//! The server over an in-memory connection: initialize, open, definition, rename, shutdown.

use std::path::Path;
use std::thread;

use lsp_server::Connection;
use serde_json::{Value, json};
use zed_lite_lsp::server;

use crate::common::{Fixture, notify, request};

#[test]
fn definition_and_rename_over_lsp() {
    let fixture = Fixture::new(
        "//- src/util.rs\npub fn helper() {}\n//- src/lib.rs\nmod util;\nfn f() { util::helper(); }",
    );
    let (server_side, client) = Connection::memory();
    let handle = thread::spawn(move || {
        return server::serve(&server_side).map_err(|err| return err.to_string());
    });
    let root = server::path_to_uri(fixture.root.path()).unwrap();
    let lib = server::path_to_uri(&fixture.path(Path::new("src/lib.rs"))).unwrap();
    let init = request(
        &client,
        1,
        "initialize",
        json!({
            "capabilities": { "general": { "positionEncodings": ["utf-8", "utf-16"] } },
            "workspaceFolders": [{ "uri": root.as_str(), "name": "case" }],
        }),
    );
    assert_eq!(init["capabilities"]["positionEncoding"], "utf-8");
    notify(&client, "initialized", json!({}));
    let text = "mod util;\nfn f() { util::helper(); }\n";
    notify(
        &client,
        "textDocument/didOpen",
        json!({ "textDocument": { "uri": lib.as_str(), "languageId": "rust", "version": 1_i32, "text": text } }),
    );
    let found = request(
        &client,
        2,
        "textDocument/definition",
        json!({ "textDocument": { "uri": lib.as_str() }, "position": { "line": 1_i32, "character": 16_i32 } }),
    );
    let first = &found[0];
    assert!(first["uri"].as_str().unwrap().ends_with("src/util.rs"));
    assert_eq!(
        first["range"]["start"],
        json!({ "line": 0_i32, "character": 7_i32 })
    );
    let edit = request(
        &client,
        3,
        "textDocument/rename",
        json!({
            "newName": "assist",
            "position": { "line": 1_i32, "character": 16_i32 },
            "textDocument": { "uri": lib.as_str() },
        }),
    );
    let changes = edit["changes"].as_object().unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[lib.as_str()][0]["newText"], "assist");
    request(&client, 4, "shutdown", Value::Null);
    notify(&client, "exit", Value::Null);
    handle.join().unwrap().unwrap();
}
