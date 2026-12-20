//! Rectangular cell selections in display coordinates.

/// Inclusive rectangle of cells: row positions in the displayed (filtered and
/// sorted) rows and positions among the visible columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    pub top: usize,
    pub bottom: usize,
    pub left: usize,
    pub right: usize,
}

impl Block {
    /// The rectangle spanned by two corners, in any order.
    pub fn new((row_a, column_a): (usize, usize), (row_b, column_b): (usize, usize)) -> Self {
        Self {
            top: row_a.min(row_b),
            bottom: row_a.max(row_b),
            left: column_a.min(column_b),
            right: column_a.max(column_b),
        }
    }

    pub fn contains(&self, row: usize, column: usize) -> bool {
        (self.top..=self.bottom).contains(&row) && (self.left..=self.right).contains(&column)
    }
}

/// Every position covered by at least one inclusive range, ascending.
pub fn span(ranges: impl Iterator<Item = (usize, usize)>) -> Vec<usize> {
    let mut ranges: Vec<_> = ranges.collect();
    ranges.sort_unstable();
    let mut out = Vec::new();
    for (start, end) in ranges {
        let from = out.last().map_or(start, |&last: &usize| start.max(last + 1));
        out.extend(from..=end);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_normalize_corners_and_spans_merge_overlaps() {
        let block = Block::new((5, 3), (2, 1));
        assert_eq!(
            block,
            Block {
                top: 2,
                bottom: 5,
                left: 1,
                right: 3
            }
        );
        assert!(block.contains(2, 1) && block.contains(5, 3));
        assert!(!block.contains(1, 1) && !block.contains(3, 4));
        assert_eq!(
            span([(4, 6), (0, 1), (5, 8), (8, 8)].into_iter()),
            [0, 1, 4, 5, 6, 7, 8]
        );
        assert!(span(std::iter::empty()).is_empty());
    }
}
