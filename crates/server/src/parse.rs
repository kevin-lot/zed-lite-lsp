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
    pub fn new(text: String) -> Option<Self> {
        let tree = match parse(&text) {
            None => return None,
            Some(tree) => tree,
        };
        return Some(Self { text, tree });
    }

    #[must_use]
    pub fn text_of(&self, node: Node<'_>) -> &str {
        return self.text.get(node.byte_range()).unwrap_or("");
    }
}

/// The named children of a node.
#[must_use]
pub fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    return node.named_children(&mut cursor).collect();
}

/// The identifier nodes that the index records as occurrences of a name.
#[must_use]
pub fn is_identifier(kind: &str) -> bool {
    return matches!(
        kind,
        "field_identifier" | "identifier" | "shorthand_field_identifier" | "type_identifier"
    );
}

#[must_use]
pub fn parse(text: &str) -> Option<Tree> {
    return PARSER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let mut parser = Parser::new();
            if parser
                .set_language(&tree_sitter_rust::LANGUAGE.into())
                .is_err()
            {
                return None;
            }
            *slot = Some(parser);
        }
        let parser = match slot.as_mut() {
            None => return None,
            Some(parser) => parser,
        };
        return parser.parse(text, None);
    });
}

/// The last segment of a type node: `a::B<C>` gives `B`.
#[must_use]
pub fn type_name<'tree>(node: Node<'tree>, text: &'tree str) -> Option<&'tree str> {
    match node.kind() {
        "generic_type" | "reference_type" => {
            let inner = match node.child_by_field_name("type") {
                None => return None,
                Some(inner) => inner,
            };
            return type_name(inner, text);
        }
        "identifier" | "type_identifier" => return text.get(node.byte_range()),
        "scoped_identifier" | "scoped_type_identifier" => {
            let name = match node.child_by_field_name("name") {
                None => return None,
                Some(name) => name,
            };
            return text.get(name.byte_range());
        }
        _ => return None,
    }
}
