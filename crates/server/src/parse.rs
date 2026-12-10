//! The parse of a Rust file with tree-sitter, and helpers for the nodes.

use std::cell::RefCell;

use tree_sitter::{Node, Parser, Tree};

thread_local! {
    // A parser is not `Sync`: each indexing thread has its own.
    static PARSER: RefCell<Option<Parser>> = const { RefCell::new(None) };
}

/// The text of a file and its syntax tree. The server does not keep it after a request.
pub struct Parsed {
    pub text: String,
    pub tree: Tree,
}

impl Parsed {
    #[must_use]
    pub fn new(text: String) -> Option<Parsed> {
        let tree = parse(&text)?;
        Some(Parsed { text, tree })
    }

    #[must_use]
    pub fn text_of(&self, node: Node<'_>) -> &str {
        self.text.get(node.byte_range()).unwrap_or("")
    }
}

/// The named children of a node.
#[must_use]
pub fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

/// The identifier nodes that the index records as occurrences of a name.
#[must_use]
pub fn is_identifier(kind: &str) -> bool {
    matches!(
        kind,
        "field_identifier" | "identifier" | "shorthand_field_identifier" | "type_identifier"
    )
}

#[must_use]
pub fn parse(text: &str) -> Option<Tree> {
    PARSER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let mut parser = Parser::new();
            parser
                .set_language(&tree_sitter_rust::LANGUAGE.into())
                .ok()?;
            *slot = Some(parser);
        }
        slot.as_mut()?.parse(text, None)
    })
}

/// The last segment of a type node: `a::B<C>` gives `B`.
#[must_use]
pub fn type_name<'t>(node: Node<'t>, text: &'t str) -> Option<&'t str> {
    match node.kind() {
        "generic_type" | "reference_type" => type_name(node.child_by_field_name("type")?, text),
        "identifier" | "type_identifier" => text.get(node.byte_range()),
        "scoped_identifier" | "scoped_type_identifier" => {
            text.get(node.child_by_field_name("name")?.byte_range())
        }
        _ => None,
    }
}
