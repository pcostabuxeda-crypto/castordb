//! Column order, visibility and pinning for the result grid.
//!
//! Columns are identified by their index in the query result ("source"
//! index). The layout only decides where, and whether, each one is shown.

/// Invariant: `order` is a permutation of the source columns with every
/// pinned column first, so `order[..pinned]` is the pinned group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnLayout {
    order: Vec<usize>,
    hidden: Vec<bool>,
    pinned: usize,
    /// Visible columns in display order, kept in step with the fields above.
    display: Vec<usize>,
    /// How many of `display` are pinned.
    display_pinned: usize,
}

impl ColumnLayout {
    pub fn new(columns: usize) -> Self {
        let mut layout = Self {
            order: (0..columns).collect(),
            hidden: vec![false; columns],
            pinned: 0,
            display: Vec::new(),
            display_pinned: 0,
        };
        layout.refresh();
        layout
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// True unless the user changed the order, pinned or hid a column.
    pub fn is_original(&self) -> bool {
        *self == Self::new(self.len())
    }

    /// Visible columns, pinned ones first, as source indices.
    pub fn display(&self) -> &[usize] {
        &self.display
    }

    pub fn pinned_count(&self) -> usize {
        self.display_pinned
    }

    pub fn is_pinned(&self, column: usize) -> bool {
        self.position(column).is_some_and(|at| at < self.pinned)
    }

    /// Hidden columns, in display order.
    pub fn hidden(&self) -> impl Iterator<Item = usize> + '_ {
        self.order.iter().copied().filter(|&column| self.hidden[column])
    }

    /// Display position of a visible source column.
    pub fn display_index(&self, column: usize) -> Option<usize> {
        self.display.iter().position(|&shown| shown == column)
    }

    /// Pins a column after the pinned ones, or unpins it to the front of the rest.
    pub fn pin(&mut self, column: usize, pin: bool) {
        let Some(at) = self.position(column) else {
            return;
        };
        if pin == (at < self.pinned) {
            return;
        }
        self.order.remove(at);
        if pin {
            self.order.insert(self.pinned, column);
            self.pinned += 1;
        } else {
            self.pinned -= 1;
            self.order.insert(self.pinned, column);
        }
        self.refresh();
    }

    /// Hides a column. The last visible column always stays.
    pub fn hide(&mut self, column: usize) {
        if column < self.hidden.len() && self.display.len() > 1 {
            self.hidden[column] = true;
            self.refresh();
        }
    }

    pub fn show(&mut self, column: usize) {
        if let Some(hidden) = self.hidden.get_mut(column) {
            *hidden = false;
            self.refresh();
        }
    }

    pub fn show_all(&mut self) {
        self.hidden.fill(false);
        self.refresh();
    }

    /// Moves `column` to the place of `target`. Both must be on the same side
    /// of the pin line; pinning is changed explicitly, never by a drop.
    /// Returns whether anything moved.
    pub fn move_to(&mut self, column: usize, target: usize) -> bool {
        let (Some(from), Some(to)) = (self.position(column), self.position(target)) else {
            return false;
        };
        if from == to || (from < self.pinned) != (to < self.pinned) {
            return false;
        }
        self.order.remove(from);
        self.order.insert(to, column);
        self.refresh();
        true
    }

    fn position(&self, column: usize) -> Option<usize> {
        self.order.iter().position(|&shown| shown == column)
    }

    fn refresh(&mut self) {
        self.display.clear();
        self.display
            .extend(self.order.iter().copied().filter(|&column| !self.hidden[column]));
        self.display_pinned = self.order[..self.pinned]
            .iter()
            .filter(|&&column| !self.hidden[column])
            .count();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_hides_and_moves_columns_without_losing_any() {
        let mut layout = ColumnLayout::new(5);
        assert!(layout.is_original());
        layout.pin(3, true);
        layout.pin(1, true);
        assert_eq!(layout.display(), [3, 1, 0, 2, 4]);
        assert_eq!(layout.pinned_count(), 2);
        assert!(layout.is_pinned(1) && !layout.is_pinned(0));

        // Unpinning puts the column first among the unpinned ones.
        layout.pin(3, false);
        assert_eq!(layout.display(), [1, 3, 0, 2, 4]);
        assert_eq!(layout.pinned_count(), 1);

        layout.hide(1);
        layout.hide(2);
        assert_eq!(layout.display(), [3, 0, 4]);
        assert_eq!(layout.pinned_count(), 0);
        assert_eq!(layout.hidden().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(layout.display_index(4), Some(2));
        assert_eq!(layout.display_index(2), None);

        // A hidden pinned column comes back pinned.
        layout.show(1);
        assert_eq!(layout.display(), [1, 3, 0, 4]);
        assert_eq!(layout.pinned_count(), 1);
        layout.show_all();
        assert_eq!(layout.display().len(), 5);
        assert!(!layout.is_original());
    }

    #[test]
    fn moves_stay_on_their_side_of_the_pin_line() {
        let mut layout = ColumnLayout::new(4);
        assert!(layout.move_to(0, 2));
        assert_eq!(layout.display(), [1, 2, 0, 3]);
        assert!(layout.move_to(3, 1));
        assert_eq!(layout.display(), [3, 1, 2, 0]);
        assert!(!layout.move_to(3, 3));

        layout.pin(2, true);
        assert_eq!(layout.display(), [2, 3, 1, 0]);
        // Dropping across the pin line does nothing.
        assert!(!layout.move_to(2, 0));
        assert!(!layout.move_to(0, 2));
        layout.pin(0, true);
        assert!(layout.move_to(0, 2));
        assert_eq!(layout.display(), [0, 2, 3, 1]);
        assert_eq!(layout.pinned_count(), 2);
        assert!(!layout.move_to(9, 0));
    }

    #[test]
    fn keeps_one_visible_column_and_ignores_unknown_ones() {
        let mut layout = ColumnLayout::new(2);
        layout.hide(0);
        layout.hide(1);
        assert_eq!(layout.display(), [1]);
        layout.hide(7);
        layout.show(7);
        layout.pin(7, true);
        assert_eq!(layout.display(), [1]);
        assert!(ColumnLayout::new(0).display().is_empty());
    }
}
