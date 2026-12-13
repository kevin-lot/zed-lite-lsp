//! The conversion between byte offsets and LSP positions, in UTF-8 or UTF-16.

use lsp_types::Position;

use crate::offset::{to_u32, to_usize};

/// The start of each line of a text.
pub struct LineIndex {
    starts: Vec<usize>,
    /// True when the client counts the columns in bytes, false in UTF-16 units.
    utf8: bool,
}

impl LineIndex {
    #[must_use]
    pub fn new(text: &str, utf8: bool) -> Self {
        // The editor does not show a BOM: line 0 starts after it.
        let mut starts = vec![text.strip_prefix('\u{feff}').map_or(0, |_| return 3)];
        starts.extend(
            text.match_indices('\n')
                .map(|(at, _)| return at.saturating_add(1)),
        );
        return Self { starts, utf8 };
    }

    /// The byte offset of a position. A column after the end of the line stops at the end.
    #[must_use]
    pub fn offset(&self, text: &str, position: Position) -> Option<usize> {
        let number = to_usize(position.line);
        let start = match self.starts.get(number).copied() {
            None => return None,
            Some(start) => start,
        };
        let end = self
            .starts
            .get(number.saturating_add(1))
            .map_or(text.len(), |next| return next.saturating_sub(1));
        let line = match text.get(start..end) {
            None => return None,
            Some(line) => line,
        };
        let column = to_usize(position.character);
        if self.utf8 {
            return Some(start.saturating_add(column.min(line.len())));
        }
        let mut units: usize = 0;
        for (at, letter) in line.char_indices() {
            if units >= column {
                return Some(start.saturating_add(at));
            }
            units = units.saturating_add(letter.len_utf16());
        }
        return Some(end);
    }

    #[must_use]
    pub fn position(&self, text: &str, offset: usize) -> Position {
        let line = self
            .starts
            .partition_point(|start| return *start <= offset)
            .saturating_sub(1);
        let start = self.starts.get(line).copied().unwrap_or(0);
        let prefix = text.get(start..offset.min(text.len())).unwrap_or("");
        let character = self.columns(prefix);
        return Position {
            character: to_u32(character),
            line: to_u32(line),
        };
    }

    /// The width of a line prefix in the units of the client.
    fn columns(&self, prefix: &str) -> usize {
        if self.utf8 {
            return prefix.len();
        }
        return prefix.encode_utf16().count();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bom_is_not_a_column() {
        let text = "\u{feff}use a;\n";
        let index = LineIndex::new(text, false);
        let at = text.find('a').unwrap();
        let position = Position {
            character: 4,
            line: 0,
        };
        assert_eq!(index.position(text, at), position);
        assert_eq!(index.offset(text, position), Some(at));
    }

    #[test]
    fn utf16_counts_surrogate_pairs() {
        let text = "a\n😀b";
        let index = LineIndex::new(text, false);
        let at = text.find('b').unwrap();
        assert_eq!(
            index.position(text, at),
            Position {
                character: 2,
                line: 1
            }
        );
        assert_eq!(
            index.offset(
                text,
                Position {
                    character: 2,
                    line: 1
                }
            ),
            Some(at)
        );
    }

    #[test]
    fn utf8_counts_bytes() {
        let text = "é=x";
        let index = LineIndex::new(text, true);
        assert_eq!(
            index.position(text, 3),
            Position {
                character: 3,
                line: 0
            }
        );
        assert_eq!(
            index.offset(
                text,
                Position {
                    character: 3,
                    line: 0
                }
            ),
            Some(3)
        );
    }
}
