//! The conversion between byte offsets and LSP positions, in UTF-8 or UTF-16.

use lsp_types::Position;

/// The start of each line of a text.
pub struct LineIndex {
    starts: Vec<usize>,
    /// True when the client counts the columns in bytes, false in UTF-16 units.
    utf8: bool,
}

impl LineIndex {
    #[must_use]
    pub fn new(text: &str, utf8: bool) -> LineIndex {
        // The editor does not show a BOM: line 0 starts after it.
        let mut starts = vec![text.strip_prefix('\u{feff}').map_or(0, |_| 3)];
        starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
        LineIndex { starts, utf8 }
    }

    /// The byte offset of a position. A column after the end of the line stops at the end.
    #[must_use]
    pub fn offset(&self, text: &str, position: Position) -> Option<usize> {
        let start = *self.starts.get(position.line as usize)?;
        let end = self
            .starts
            .get(position.line as usize + 1)
            .map_or(text.len(), |next| next - 1);
        let line = text.get(start..end)?;
        let column = position.character as usize;
        if self.utf8 {
            return Some(start + column.min(line.len()));
        }
        let mut units = 0;
        for (at, c) in line.char_indices() {
            if units >= column {
                return Some(start + at);
            }
            units += c.len_utf16();
        }
        Some(end)
    }

    #[must_use]
    pub fn position(&self, text: &str, offset: usize) -> Position {
        let line = self
            .starts
            .partition_point(|start| *start <= offset)
            .saturating_sub(1);
        let start = self.starts.get(line).copied().unwrap_or(0);
        let prefix = text.get(start..offset.min(text.len())).unwrap_or("");
        let character = self.columns(prefix);
        Position {
            character: u32::try_from(character).unwrap_or(u32::MAX),
            line: u32::try_from(line).unwrap_or(u32::MAX),
        }
    }

    /// The width of a line prefix in the units of the client.
    fn columns(&self, prefix: &str) -> usize {
        if self.utf8 {
            return prefix.len();
        }
        prefix.encode_utf16().count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bom_is_not_a_column() {
        let text = "\u{feff}use a;\n";
        let index = LineIndex::new(text, false);
        let a = text.find('a').unwrap();
        let position = Position {
            character: 4,
            line: 0,
        };
        assert_eq!(index.position(text, a), position);
        assert_eq!(index.offset(text, position), Some(a));
    }

    #[test]
    fn utf16_counts_surrogate_pairs() {
        let text = "a\n😀b";
        let index = LineIndex::new(text, false);
        let b = text.find('b').unwrap();
        assert_eq!(
            index.position(text, b),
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
            Some(b)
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
