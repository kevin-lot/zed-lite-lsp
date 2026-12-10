//! The server over an in-memory connection: initialize, open, definition, shutdown.

// In a test module: clippy.toml then allows `expect()` and `unwrap()` in the helpers too.
#[cfg(test)]
mod common;

use std::thread;

use common::{notify, request};
use lsp_server::Connection;
use serde_json::{Value, json};
use zed_lite_lsp::server;

#[test]
fn definition_over_lsp() {
    let fixture = common::Fixture::new(
        "//- src/util.rs\npub fn helper() {}\n//- src/lib.rs\nmod util;\nfn f() { util::helper(); }",
    );
    let (server_side, client) = Connection::memory();
    let handle = thread::spawn(move || server::serve(&server_side).map_err(|err| err.to_string()));
    let root = zed_lite_lsp::server::path_to_uri(fixture.root.path()).unwrap();
    let lib = zed_lite_lsp::server::path_to_uri(&fixture.path(std::path::Path::new("src/lib.rs")))
        .unwrap();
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
        json!({ "textDocument": { "uri": lib.as_str(), "languageId": "rust", "version": 1, "text": text } }),
    );
    let found = request(
        &client,
        2,
        "textDocument/definition",
        json!({ "textDocument": { "uri": lib.as_str() }, "position": { "line": 1, "character": 16 } }),
    );
    let first = &found[0];
    assert!(first["uri"].as_str().unwrap().ends_with("src/util.rs"));
    assert_eq!(
        first["range"]["start"],
        json!({ "line": 0, "character": 7 })
    );
    request(&client, 3, "shutdown", Value::Null);
    notify(&client, "exit", Value::Null);
    handle.join().unwrap().unwrap();
}
