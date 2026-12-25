//! A drag stays in the widget until release. Moving the pointer schedules a
//! redraw without rebuilding the workspace, its table list or the SVG export.
use super::minimap::{self, Map};
use super::palette;
use super::{drawing, height, msg, ui, Action, Message, Scene, HEADER, ROW, WIDTH};
use iced::advanced::graphics::geometry::Renderer as _;
use iced::advanced::widget::{tree, Tree};
use iced::advanced::{layout, renderer, Clipboard, Layout, Renderer as _, Shell, Widget};
use iced::widget::canvas::{Frame, Path, Stroke, Text};
use iced::{
    alignment, mouse, Color, Event, Fill, Font, Length, Point, Rectangle, Renderer, Size, Theme, Vector,
};

const TITLE_SCALE: f32 = 0.25;

#[derive(Clone, Copy)]
struct Drag {
    table: Option<usize>,
    start: Point,
    scale: f32,
    delta: Vector,
    /// Set while the pointer moves the view on the minimap: the grab offset
    /// from the visible area's centre, in diagram units, and the pan it gives.
    minimap: Option<(Vector, Vector)>,
}

impl Drag {
    fn moved(&mut self, position: Point) {
        // Always measure from the press, even when the OS coalesces events.
        self.delta = (position - self.start) * (1.0 / self.scale);
    }
}

impl Scene {
    /// The minimap's mapping while no table is being dragged.
    fn map(&self, bounds: Rectangle) -> Option<Map> {
        Map::new(minimap::panel(bounds), self.content(|i| self.positions[i]))
    }

    /// The pan that keeps the grabbed point of the visible area under `position`.
    fn minimap_pan(&self, bounds: Rectangle, map: Map, position: Point, offset: Vector) -> Vector {
        self.pan_to(bounds.size(), map.to_world(position) - offset)
    }
}

impl Widget<Message, Theme, Renderer> for &Scene {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Option<Drag>>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(None::<Drag>)
    }

    fn size(&self) -> Size<Length> {
        Size::new(Fill, Fill)
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        let node = layout::atomic(limits, Fill, Fill);
        self.canvas.set(node.size());
        node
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
        let bounds = layout.bounds();
        let drag = tree.state.downcast_mut::<Option<Drag>>();
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(start) = cursor.position_over(bounds) else {
                    return;
                };
                if minimap::toggle(bounds, self.minimap).contains(start) {
                    shell.publish(msg(Action::Minimap(!self.minimap)));
                    shell.capture_event();
                    return;
                }
                if let Some(map) = self
                    .map(bounds)
                    .filter(|map| self.minimap && map.panel.contains(start))
                {
                    // Grabbing the visible area keeps its offset; a click elsewhere centres there.
                    let visible = self.visible(bounds, self.pan);
                    let at = map.to_world(start);
                    let offset = if visible.contains(at) {
                        at - visible.center()
                    } else {
                        Vector::ZERO
                    };
                    *drag = Some(Drag {
                        table: None,
                        start,
                        scale: 1.0,
                        delta: Vector::ZERO,
                        minimap: Some((offset, self.minimap_pan(bounds, map, start, offset))),
                    });
                    shell.request_redraw();
                    shell.capture_event();
                    return;
                }
                let table = self.hit(bounds.size(), Point::ORIGIN + (start - bounds.position()));
                *drag = Some(Drag {
                    table,
                    start,
                    scale: if table.is_some() {
                        self.scale(bounds.size())
                    } else {
                        1.0
                    },
                    delta: Vector::ZERO,
                    minimap: None,
                });
                shell.publish(msg(Action::Select(table)));
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                let Some(drag) = drag else { return };
                if let Some((offset, pan)) = &mut drag.minimap {
                    if let Some(map) = self.map(bounds) {
                        *pan = self.minimap_pan(bounds, map, *position, *offset);
                    }
                } else {
                    drag.moved(*position);
                }
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | Event::Mouse(mouse::Event::CursorLeft)
            | Event::Window(iced::window::Event::Unfocused) => {
                let Some(mut drag) = drag.take() else { return };
                if let Some((_, pan)) = drag.minimap {
                    shell.publish(msg(Action::PanTo(pan)));
                    shell.capture_event();
                    return;
                }
                if matches!(event, Event::Mouse(mouse::Event::ButtonReleased(_))) {
                    if let Some(position) = cursor.land().position() {
                        drag.moved(position);
                    }
                }
                shell.publish(msg(Action::Dragged(drag.table, drag.delta)));
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) if drag.is_none() => {
                let Some(p) = cursor.position_over(bounds) else {
                    return;
                };
                let n = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => *y,
                    mouse::ScrollDelta::Pixels { y, .. } => *y / 60.0,
                };
                // Over the minimap, zoom around the middle of the canvas instead.
                let over_minimap = self.minimap && minimap::panel(bounds).contains(p);
                shell.publish(msg(Action::Wheel(
                    1.14_f32.powf(n.clamp(-4.0, 4.0)),
                    if over_minimap {
                        Vector::ZERO
                    } else {
                        p - bounds.center()
                    },
                )));
            }
            _ => return,
        }
        shell.capture_event();
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &Renderer,
    ) -> mouse::Interaction {
        let bounds = layout.bounds();
        let on_minimap = |p: Point| {
            minimap::toggle(bounds, self.minimap).contains(p)
                || (self.minimap && minimap::panel(bounds).contains(p))
        };
        if tree.state.downcast_ref::<Option<Drag>>().is_some() {
            mouse::Interaction::Grabbing
        } else if cursor.position().is_some_and(on_minimap) {
            mouse::Interaction::Pointer
        } else if cursor.is_over(bounds) {
            mouse::Interaction::Grab
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clip) = bounds.intersection(viewport) else {
            return;
        };
        let drag = *tree.state.downcast_ref::<Option<Drag>>();
        let mut pan = self.pan;
        match drag {
            Some(Drag {
                minimap: Some((_, to)),
                ..
            }) => pan = to,
            Some(Drag {
                table: None, delta, ..
            }) => pan += delta,
            _ => {}
        }
        let position = |i| match drag {
            Some(Drag {
                table: Some(id),
                delta,
                ..
            }) if id == i => self.positions[i] + delta,
            _ => self.positions[i],
        };
        let size = bounds.size();
        let scale = self.scale(size);
        let origin = bounds.center() + pan - (self.center - Point::ORIGIN) * scale;
        let view = Rectangle::new(
            Point::ORIGIN + (clip.position() - origin) * (1.0 / scale),
            clip.size() * (1.0 / scale),
        )
        .expand(5.0);
        renderer.start_layer(clip);
        renderer.with_translation(bounds.position() - Point::ORIGIN, |renderer| {
            renderer.draw_geometry(self.backdrop.draw(renderer, size, background));
            let mut lines = Frame::new(renderer, size);
            lines.translate(origin - bounds.position());
            lines.scale(scale);
            for link in &self.schema.links {
                let (a, b) = (link.from, link.to);
                // Keep the side of each bend stable while panning.
                let points = drawing::curve(
                    position(a.table),
                    a.column,
                    position(b.table),
                    b.column,
                    self.center.x,
                );
                // A cubic stays within its control points' bounding box.
                if points.iter().all(|p| p.x < view.x)
                    || points.iter().all(|p| p.y < view.y)
                    || points.iter().all(|p| p.x > view.x + view.width)
                    || points.iter().all(|p| p.y > view.y + view.height)
                {
                    continue;
                }
                let color = match self.selected {
                    Some(i) if i == a.table || i == b.table => ui::ACCENT.get(),
                    Some(_) => palette::LINK_DIM.get(),
                    None => palette::LINK.get(),
                };
                draw_link(&mut lines, points, color);
            }
            renderer.draw_geometry(lines.into_geometry());
        });
        // Iced paints text after all meshes in a layer. Batch disjoint cards
        // together and start another layer only where a card covers text.
        let mut occupied = Vec::<Rectangle>::new();

        let order = (0..self.positions.len())
            .filter(|&i| Some(i) != self.selected)
            .chain(self.selected);
        for i in order {
            let at = origin + (position(i) - Point::ORIGIN) * scale;
            let size = Size::new(
                (WIDTH + 5.0) * scale,
                (height(self.schema.tables[i].columns.len()) + 8.0) * scale,
            );
            let top_left = at - Vector::new(2.0, 2.0) * scale;
            let Some(card_clip) = clip.intersection(&Rectangle::new(top_left, size)) else {
                continue;
            };
            if scale >= TITLE_SCALE {
                if occupied.iter().any(|r| r.intersects(&card_clip)) {
                    renderer.end_layer();
                    renderer.start_layer(clip);
                    occupied.clear();
                }
                occupied.push(card_clip);
            }
            // Translation alone never invalidates local card geometry.
            let card = self.cards[i].draw(renderer, size, |frame| {
                frame.scale(scale);
                frame.translate(Vector::new(2.0, 2.0));
                self.draw_card(frame, i, scale);
            });
            renderer.with_translation(top_left - Point::ORIGIN, |renderer| renderer.draw_geometry(card));
        }
        renderer.end_layer();
        self.draw_minimap(renderer, bounds, clip, pan, drag, &position);
    }
}

impl Scene {
    /// Drawn in its own layer so it covers the cards and their text.
    fn draw_minimap(
        &self,
        renderer: &mut Renderer,
        bounds: Rectangle,
        clip: Rectangle,
        pan: Vector,
        drag: Option<Drag>,
        position: &dyn Fn(usize) -> Point,
    ) {
        let moving_table = matches!(drag, Some(Drag { table: Some(_), .. }));
        // Drawn with the canvas origin at (0, 0).
        let local_bounds = Rectangle::new(Point::ORIGIN, bounds.size());
        let region = if self.minimap {
            minimap::panel(local_bounds)
        } else {
            minimap::toggle(local_bounds, false)
        };
        let absolute = region + (bounds.position() - Point::ORIGIN);
        let offset = absolute.position() - Point::ORIGIN;
        // A layer and frames no larger than the minimap keep its cost off the rest of the canvas.
        let Some(layer) = clip.intersection(&absolute.expand(1.0)) else {
            return;
        };
        let frame = |renderer: &Renderer| {
            let mut frame = Frame::new(renderer, region.size());
            frame.translate(Point::ORIGIN - region.position());
            frame
        };
        renderer.start_layer(layer);
        renderer.with_translation(offset, |renderer| {
            if !self.minimap {
                let mut button = frame(renderer);
                minimap::draw_button(&mut button, local_bounds);
                renderer.draw_geometry(button.into_geometry());
                return;
            }
            let Some(map) = Map::new(region, self.content(position)) else {
                return;
            };
            // Only a dragged table changes the blocks every frame; otherwise reuse them.
            let blocks = if moving_table {
                let mut frame = Frame::new(renderer, region.size());
                self.draw_overview(&mut frame, map, position);
                frame.into_geometry()
            } else {
                self.overview.draw(renderer, region.size(), |frame| {
                    self.draw_overview(frame, map, position)
                })
            };
            renderer.draw_geometry(blocks);
            let mut chrome = frame(renderer);
            minimap::draw_chrome(&mut chrome, map, self.visible(bounds, pan), local_bounds);
            renderer.draw_geometry(chrome.into_geometry());
        });
        renderer.end_layer();
    }
}

fn background(frame: &mut Frame) {
    frame.fill_rectangle(Point::ORIGIN, frame.size(), palette::CANVAS.get());
    for y in (1..frame.height() as usize).step_by(22) {
        for x in (1..frame.width() as usize).step_by(22) {
            frame.fill_rectangle(
                Point::new(x as f32, y as f32),
                Size::new(2.0, 2.0),
                palette::DOTS.get(),
            );
        }
    }
}

fn draw_link(frame: &mut Frame, [a, b, c, d]: [Point; 4], color: Color) {
    let curve = Path::new(|p| {
        p.move_to(a);
        p.bezier_curve_to(b, c, d);
    });
    frame.stroke(&curve, Stroke::default().with_width(2.3).with_color(color));
    frame.fill(&Path::circle(a, 4.0), color);
    frame.fill_rectangle(d - Vector::new(4.0, 4.0), Size::new(8.0, 8.0), color);
}

impl Scene {
    fn draw_card(&self, frame: &mut Frame, i: usize, scale: f32) {
        let table = &self.schema.tables[i];
        let size = Size::new(WIDTH, height(table.columns.len()));
        let selected = self.selected == Some(i);
        let dim = self.selected.is_some() && !selected && !self.linked[i];
        let tint = |color: Color| if dim { color.scale_alpha(0.52) } else { color };
        let edge = if selected {
            ui::ACCENT.get()
        } else if self.linked[i] {
            palette::LINKED.get()
        } else {
            palette::CARD_EDGE.get()
        };
        let card = Path::rounded_rectangle(Point::ORIGIN, size, 10.0.into());
        frame.with_save(|f| {
            f.translate(Vector::new(2.0, 5.0));
            f.fill(&card, tint(palette::SHADOW.get()));
        });
        frame.fill(
            &card,
            if dim {
                palette::CARD_DIM.get()
            } else {
                palette::CARD.get()
            },
        );
        frame.stroke(&card, Stroke::default().with_width(1.6).with_color(tint(edge)));
        frame.fill_rectangle(
            Point::new(1.0, HEADER),
            Size::new(WIDTH - 2.0, 1.0),
            tint(palette::RULE.get()),
        );
        if selected {
            for &column in &self.marked {
                let top = HEADER + column as f32 * ROW;
                frame.fill_rectangle(
                    Point::new(1.0, top + 1.0),
                    Size::new(WIDTH - 2.0, ROW - 1.0),
                    ui::ACCENT.scale_alpha(0.22),
                );
                frame.fill_rectangle(
                    Point::new(1.0, top + 1.0),
                    Size::new(4.0, ROW - 1.0),
                    ui::ACCENT.get(),
                );
            }
        }
        if scale < TITLE_SCALE {
            return;
        }
        let icon = Path::new(|p| {
            p.rounded_rectangle(Point::new(12.0, 15.0), Size::new(14.0, 13.0), 2.0.into());
            p.move_to(Point::new(12.0, 20.0));
            p.line_to(Point::new(26.0, 20.0));
            p.move_to(Point::new(17.0, 20.0));
            p.line_to(Point::new(17.0, 28.0));
        });
        frame.stroke(&icon, Stroke::default().with_color(tint(palette::GLYPH.get())));
        let mut text = |content: String, x, y, size, color, font, align_x| {
            frame.fill_text(Text {
                content,
                position: Point::new(x, y),
                size: iced::Pixels(size),
                color: tint(color),
                font,
                align_x,
                align_y: alignment::Vertical::Center,
                ..Text::default()
            });
        };
        use iced::advanced::text::Alignment::{Left, Right};
        text(
            drawing::label(&table.table.display_name(), 33),
            35.0,
            HEADER / 2.0,
            15.0,
            palette::TITLE.get(),
            ui::BOLD,
            Left,
        );
        if scale < 0.4 {
            return;
        }
        for (j, col) in table.columns.iter().enumerate() {
            let y = HEADER + (j as f32 + 0.5) * ROW;
            let key = self.foreign[i][j];
            if col.primary_key || key {
                let tag = if col.primary_key && key {
                    "P/F"
                } else if key {
                    "FK"
                } else {
                    "PK"
                };
                text(
                    tag.into(),
                    12.0,
                    y,
                    10.0,
                    if col.primary_key {
                        ui::ORANGE.get()
                    } else {
                        ui::ACCENT.get()
                    },
                    ui::BOLD,
                    Left,
                );
            }
            text(
                drawing::label(&col.name, 17),
                38.0,
                y,
                13.0,
                palette::NAME.get(),
                Font::DEFAULT,
                Left,
            );
            text(
                drawing::label(&col.data_type.to_lowercase(), 12),
                255.0,
                y,
                11.0,
                palette::KIND.get(),
                Font::DEFAULT,
                Right,
            );
        }
    }
}
