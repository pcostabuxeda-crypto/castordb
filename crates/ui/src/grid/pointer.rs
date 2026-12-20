//! Wraps the grid to report what plain mouse areas cannot: the keyboard
//! modifiers held at a click (for Shift/Ctrl selection) and where a
//! right-click happened (to place the context menu).

use iced::advanced::widget::{tree, Operation, Tree};
use iced::advanced::{layout, mouse, overlay, renderer, Clipboard, Layout, Shell, Widget};
use iced::{keyboard, Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, Vector};

use super::GridAction;
use crate::app::Message;

pub fn pointer<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    Element::new(Pointer {
        content: content.into(),
    })
}

struct Pointer<'a> {
    content: Element<'a, Message>,
}

#[derive(Default)]
struct State {
    modifiers: keyboard::Modifiers,
}

impl Widget<Message, Theme, Renderer> for Pointer<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let bounds = layout.bounds();
        match event {
            Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) => state.modifiers = *modifiers,
            // Published before the cell's own message, so the click sees it.
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if cursor.is_over(bounds) => {
                shell.publish(Message::Grid(GridAction::Pressed(state.modifiers)));
            }
            _ => {}
        }
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        // After the cell has named itself as the target.
        if let (Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)), Some(point)) =
            (event, cursor.position_in(bounds))
        {
            shell.publish(Message::Grid(GridAction::Menu(point)));
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

/// Keeps a menu of `size` inside `bounds`, opening at `point` when it fits.
pub fn place(point: Point, size: Size, bounds: Size) -> Point {
    let fit = |at: f32, length: f32, room: f32| {
        if at + length <= room {
            at
        } else if at >= length {
            at - length
        } else {
            (room - length).max(0.0)
        }
    };
    Point::new(
        fit(point.x, size.width, bounds.width),
        fit(point.y, size.height, bounds.height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_flip_or_shift_to_stay_inside_the_grid() {
        let menu = Size::new(200.0, 300.0);
        let grid = Size::new(800.0, 500.0);
        assert_eq!(place(Point::new(10.0, 20.0), menu, grid), Point::new(10.0, 20.0));
        // Near the right and bottom edges it opens left of and above the pointer.
        assert_eq!(
            place(Point::new(700.0, 450.0), menu, grid),
            Point::new(500.0, 150.0)
        );
        // Too tall to open above or below: pinned to the top.
        assert_eq!(
            place(Point::new(50.0, 100.0), Size::new(200.0, 600.0), grid),
            Point::new(50.0, 0.0)
        );
    }
}
