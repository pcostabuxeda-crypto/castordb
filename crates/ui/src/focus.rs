//! Keyboard focus: moves it between fields and scrolls to what it reaches.

use iced::advanced::widget::operation::{
    self, focusable, scrollable::AbsoluteOffset, Focusable, Outcome, Scrollable,
};
use iced::advanced::widget::{operate, Id, Operation};
use iced::{Rectangle, Task, Vector};

/// Room kept around a field that is scrolled into view, for its label.
const MARGIN: f32 = 28.0;
/// Iced draws scroll bars over the content.
const SCROLLBAR: f32 = 10.0;

/// Focuses the next (or previous) field, only inside `scope` when there is one.
pub fn step<T: Send + 'static>(backwards: bool, scope: Option<Id>) -> Task<T> {
    let next: Box<dyn Operation<T>> = if backwards {
        Box::new(focusable::focus_previous())
    } else {
        Box::new(focusable::focus_next())
    };
    match scope {
        Some(id) => {
            operate(operation::scope(id.clone(), next)).chain(operate(operation::scope(id, show_focused())))
        }
        None => operate(next).chain(operate(show_focused())),
    }
}

/// Sends `message` unless a field or an editor is taking what is typed.
pub fn unless_typing<T: Clone + Send + 'static>(message: T) -> Task<T> {
    operate(focusable::count()).then(move |count| match count.focused {
        None => Task::done(message.clone()),
        Some(_) => Task::none(),
    })
}

pub fn clear<T: Send + 'static>() -> Task<T> {
    operate(focusable::unfocus())
}

/// Scrolls `target` just enough to show an area of its content, given as where
/// it starts and how long it is. `None` leaves the horizontal position alone.
pub fn show<T: Send + 'static>(target: Id, vertical: (f32, f32), horizontal: Option<(f32, f32)>) -> Task<T> {
    operate(showing(target, vertical, horizontal))
}

pub fn showing<T>(target: Id, vertical: (f32, f32), horizontal: Option<(f32, f32)>) -> impl Operation<T> {
    Show {
        target,
        vertical,
        horizontal,
    }
}

/// The offset nearest to `offset` that shows `length` from `start` in `room`.
fn offset_showing(offset: f32, room: f32, (start, length): (f32, f32)) -> f32 {
    if start < offset || length > room {
        start.max(0.0)
    } else {
        offset.max(start + length - room)
    }
}

struct Show {
    target: Id,
    vertical: (f32, f32),
    horizontal: Option<(f32, f32)>,
}

impl<T> Operation<T> for Show {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<T>)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        content: Rectangle,
        translation: Vector,
        state: &mut dyn Scrollable,
    ) {
        if id != Some(&self.target) {
            return;
        }
        let bar = |overflows: bool| if overflows { SCROLLBAR } else { 0.0 };
        let height = bounds.height - bar(content.width > bounds.width);
        let width = bounds.width - bar(content.height > bounds.height);
        state.scroll_to(AbsoluteOffset {
            x: self
                .horizontal
                .map(|area| offset_showing(translation.x, width, area)),
            y: Some(offset_showing(translation.y, height, self.vertical)),
        });
    }
}

/// Finds the focused field and scrolls the closest scrollable around it.
pub fn show_focused<T: 'static>() -> impl Operation<T> {
    ShowFocused::default()
}

#[derive(Default)]
struct ShowFocused {
    /// Scrollables met so far, which is how the second pass finds one again.
    count: usize,
    /// The scrollable whose children come next.
    entering: Option<Around>,
    around: Option<Around>,
    scroll: Option<(usize, f32)>,
}

#[derive(Clone, Copy)]
struct Around {
    index: usize,
    offset: f32,
    height: f32,
    top: f32,
}

impl<T> Operation<T> for ShowFocused {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<T>)) {
        let outer = self.around;
        self.around = self.entering.take().or(outer);
        operate(self);
        self.around = outer;
    }

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        bounds: Rectangle,
        content: Rectangle,
        translation: Vector,
        _: &mut dyn Scrollable,
    ) {
        self.entering = Some(Around {
            index: self.count,
            offset: translation.y,
            height: bounds.height,
            top: content.y,
        });
        self.count += 1;
    }

    fn focusable(&mut self, _: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
        let Some(around) = self.around.filter(|_| state.is_focused()) else {
            return;
        };
        let field = (bounds.y - around.top - MARGIN, bounds.height + 2.0 * MARGIN);
        let offset = offset_showing(around.offset, around.height, field);
        if (offset - around.offset).abs() > f32::EPSILON {
            self.scroll = Some((around.index, offset));
        }
    }

    fn finish(&self) -> Outcome<T> {
        match self.scroll {
            Some((index, offset)) => Outcome::Chain(Box::new(ScrollNth { left: index, offset })),
            None => Outcome::None,
        }
    }
}

struct ScrollNth {
    /// Scrollables to pass before the one to move.
    left: usize,
    offset: f32,
}

impl<T> Operation<T> for ScrollNth {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<T>)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        _: Rectangle,
        _: Rectangle,
        _: Vector,
        state: &mut dyn Scrollable,
    ) {
        if self.left == 0 {
            state.scroll_to(AbsoluteOffset {
                x: None,
                y: Some(self.offset),
            });
        }
        self.left = self.left.wrapping_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolls_only_as_far_as_needed() {
        // Already in view.
        assert_eq!(offset_showing(100.0, 200.0, (150.0, 30.0)), 100.0);
        // Above, below, and before the start.
        assert_eq!(offset_showing(100.0, 200.0, (60.0, 30.0)), 60.0);
        assert_eq!(offset_showing(100.0, 200.0, (290.0, 30.0)), 120.0);
        assert_eq!(offset_showing(10.0, 200.0, (-20.0, 30.0)), 0.0);
        // Longer than the room: its start wins.
        assert_eq!(offset_showing(0.0, 200.0, (50.0, 300.0)), 50.0);
    }
}
