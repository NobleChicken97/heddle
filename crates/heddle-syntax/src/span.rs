//! Byte spans into a single source file.

use std::ops::Range;

/// A half-open range of byte offsets into one source file.
///
/// Spans are deliberately small (`u32` offsets) and `Copy`: they are attached
/// to every token and every diagnostic, and source files are capped at 4 GiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Span {
    start: u32,
    end: u32,
}

impl Span {
    /// Creates a span from byte offsets.
    ///
    /// Both offsets must lie on the same file and `start <= end`.
    #[must_use]
    pub const fn new(start: u32, end: u32) -> Self {
        debug_assert!(start <= end, "span start must not exceed end");
        Self { start, end }
    }

    /// An empty span positioned at `at`.
    #[must_use]
    pub const fn empty(at: u32) -> Self {
        Self::new(at, at)
    }

    /// The first byte offset in the span.
    #[must_use]
    pub const fn start(self) -> u32 {
        self.start
    }

    /// One past the last byte offset in the span.
    #[must_use]
    pub const fn end(self) -> u32 {
        self.end
    }

    /// Length in bytes.
    #[must_use]
    pub const fn len(self) -> u32 {
        self.end - self.start
    }

    /// Whether the span contains no bytes.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// Whether `offset` lies inside the span.
    #[must_use]
    pub const fn contains(self, offset: u32) -> bool {
        self.start <= offset && offset < self.end
    }

    /// Whether `other` is fully contained in `self`.
    #[must_use]
    pub const fn contains_span(self, other: Self) -> bool {
        self.start <= other.start && other.end <= self.end
    }

    /// The smallest span covering both `self` and `other`.
    #[must_use]
    pub fn cover(self, other: Self) -> Self {
        Self::new(self.start.min(other.start), self.end.max(other.end))
    }

    /// The span as a range, for slicing source text.
    #[must_use]
    pub const fn range(self) -> Range<u32> {
        self.start..self.end
    }
}

impl From<Range<u32>> for Span {
    fn from(range: Range<u32>) -> Self {
        Self::new(range.start, range.end)
    }
}

#[cfg(test)]
mod tests {
    use super::Span;

    #[test]
    fn empty_span_is_empty() {
        let span = Span::empty(7);
        assert!(span.is_empty());
        assert_eq!(span.len(), 0);
        assert!(!span.contains(7));
    }

    #[test]
    fn contains_is_half_open() {
        let span = Span::new(4, 8);
        assert!(!span.contains(3));
        assert!(span.contains(4));
        assert!(span.contains(7));
        assert!(!span.contains(8));
    }

    #[test]
    fn cover_spans_both() {
        let a = Span::new(4, 8);
        let b = Span::new(2, 20);
        assert_eq!(a.cover(b), Span::new(2, 20));
        assert_eq!(b.cover(a), Span::new(2, 20));
    }

    #[test]
    fn contains_span_is_inclusive_of_edges() {
        let outer = Span::new(0, 10);
        assert!(outer.contains_span(Span::new(0, 10)));
        assert!(outer.contains_span(Span::empty(10)));
        assert!(!outer.contains_span(Span::new(9, 11)));
    }
}
