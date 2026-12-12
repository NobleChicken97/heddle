//! Byte offset to line/column mapping for diagnostics.

/// Maps byte offsets in one file to 1-based line and column numbers.
///
/// Lines are split on `\n`; a `\r\n` line ending leaves the `\r` at the end of the line
/// and does not shift columns. Columns count characters, not bytes, so a diagnostic under
/// a multi-byte character points at the character the reader sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineIndex {
    starts: Vec<u32>,
    len: u32,
}

impl LineIndex {
    /// Builds an index for `text`.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let mut starts = vec![0_u32];
        for (offset, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                starts.push(u32::try_from(offset + 1).unwrap_or(u32::MAX));
            }
        }
        Self {
            starts,
            len: u32::try_from(text.len()).unwrap_or(u32::MAX),
        }
    }

    /// Returns the 1-based `(line, column)` for a byte offset.
    ///
    /// Offsets past the end of the file clamp to the final line.
    #[must_use]
    pub fn line_col(&self, text: &str, offset: u32) -> (u32, u32) {
        let offset = offset.min(self.len);
        let line = match self.starts.binary_search(&offset) {
            Ok(index) => index,
            Err(index) => index - 1,
        };
        let line_start = self.starts[line] as usize;
        let column = text
            .get(line_start..offset as usize)
            .map_or(1, |slice| slice.chars().count() + 1);
        (
            u32::try_from(line + 1).unwrap_or(u32::MAX),
            u32::try_from(column).unwrap_or(u32::MAX),
        )
    }

    /// The number of lines in the file.
    #[must_use]
    pub fn line_count(&self) -> u32 {
        u32::try_from(self.starts.len()).unwrap_or(u32::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::LineIndex;

    #[test]
    fn first_line_first_column() {
        let src = "abc";
        assert_eq!(LineIndex::new(src).line_col(src, 0), (1, 1));
    }

    #[test]
    fn advances_across_newlines() {
        let src = "abc\ndef\n";
        let index = LineIndex::new(src);
        assert_eq!(index.line_col(src, 0), (1, 1));
        assert_eq!(index.line_col(src, 3), (1, 4));
        assert_eq!(index.line_col(src, 4), (2, 1));
        assert_eq!(index.line_col(src, 6), (2, 3));
        assert_eq!(index.line_col(src, 8), (3, 1));
        assert_eq!(index.line_count(), 3);
    }

    #[test]
    fn columns_count_characters_not_bytes() {
        let src = "éé x";
        let index = LineIndex::new(src);
        // "éé " is four bytes but three characters.
        assert_eq!(index.line_col(src, 4), (1, 3));
        assert_eq!(index.line_col(src, 5), (1, 4));
    }

    #[test]
    fn offset_past_end_clamps() {
        let src = "a\nb";
        assert_eq!(LineIndex::new(src).line_col(src, 999), (2, 2));
    }

    #[test]
    fn crlf_does_not_shift_the_next_line() {
        let src = "a\r\nb";
        let index = LineIndex::new(src);
        assert_eq!(index.line_col(src, 3), (2, 1));
    }
}
