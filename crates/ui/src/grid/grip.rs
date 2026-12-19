//! A column separator with an independent hit area, so dragging never sorts.

use iced::advanced::widget::{tree, Tree};
use iced::advanced::{layout, mouse, renderer, Clipboard, Layout, Renderer as _, Shell, Widget};
use iced::{Element, Event, Length, Rectangle, Renderer, Size, Theme};

use super::HEADER_HEIGHT;
use crate::app::Message;
use crate::design as ui;

pub const WIDTH: f32 = 9.0;

pub fn grip(index: usize, width: f32, extra: f32) -> Element<'static, Message> {
    Element::new(Grip { index, width, extra })
}

struct Grip {
    index: usize,
    width: f32,
    extra: f32,
}

#[derive(Default)]
struct State {
    click: Option<mouse::Click>,
    // Pointer x and the displayed column width at the start of the drag.
    start: Option<(f32, f32)>,
}

impl Widget<Message, Theme, Renderer> for Grip {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(WIDTH.into(), HEADER_HEIGHT.into())
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::atomic(limits, WIDTH, HEADER_HEIGHT)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(point) = cursor.position_over(layout.bounds()) else {
                    return;
                };
                let click = mouse::Click::new(point, mouse::Button::Left, state.click);
                if click.kind() == mouse::click::Kind::Double {
                    shell.publish(Message::AutoFitColumns);
                    state.start = None;
                } else {
                    state.start = Some((point.x, self.width));
                }
                state.click = Some(click);
                shell.capture_event();
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if let (Some((origin, width)), Some(point)) = (state.start, cursor.land().position()) {
                    shell.publish(Message::ResizeColumn {
                        index: self.index,
                        width: width + point.x - origin,
                        extra: self.extra,
                    });
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | Event::Window(iced::window::Event::Unfocused)
                if state.start.is_some() =>
            {
                state.start = None;
                shell.request_redraw();
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &Renderer,
    ) -> mouse::Interaction {
        if tree.state.downcast_ref::<State>().start.is_some() || cursor.is_over(layout.bounds()) {
            mouse::Interaction::ResizingColumn
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let active = tree.state.downcast_ref::<State>().start.is_some() || cursor.is_over(bounds);
        renderer.fill_quad(
            renderer::Quad {
                bounds,
                ..Default::default()
            },
            ui::RAISED,
        );
        let line = Rectangle {
            x: bounds.center_x() - 0.5,
            y: bounds.y + 10.0,
            width: if active { 2.0 } else { 1.0 },
            height: bounds.height - 20.0,
        };
        renderer.fill_quad(
            renderer::Quad {
                bounds: line,
                ..Default::default()
            },
            if active { ui::ACCENT } else { ui::MUTED },
        );
    }
}
