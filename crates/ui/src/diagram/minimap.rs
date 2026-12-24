//! Overview of the whole diagram in the canvas's bottom-right corner: one
//! block per table and the visible area, which can be clicked or dragged.
use super::palette;
use super::{height, ui, Scene, WIDTH};
use iced::widget::canvas::{Frame, Path, Stroke};
use iced::{Point, Rectangle, Size, Vector};

const MAX: Size = Size::new(220.0, 150.0);
const MARGIN: f32 = 12.0;
const INSET: f32 = 8.0;
/// The folded minimap: a square button in the same corner.
const BUTTON: f32 = 30.0;
/// The fold handle in the open panel's top-right corner.
const HANDLE: f32 = 20.0;

/// The open panel, sized to the canvas so a narrow window keeps room for the diagram.
pub(super) fn panel(bounds: Rectangle) -> Rectangle {
    let size = Size::new(
        MAX.width.min(bounds.width * 0.4),
        MAX.height.min(bounds.height * 0.4),
    );
    Rectangle::new(
        Point::new(
            bounds.x + bounds.width - MARGIN - size.width,
            bounds.y + bounds.height - MARGIN - size.height,
        ),
        size,
    )
}

/// The control that folds (open) or unfolds (folded) the minimap.
pub(super) fn toggle(bounds: Rectangle, open: bool) -> Rectangle {
    if open {
        let panel = panel(bounds);
        Rectangle::new(
            Point::new(panel.x + panel.width - HANDLE - 2.0, panel.y + 2.0),
            Size::new(HANDLE, HANDLE),
        )
    } else {
        Rectangle::new(
            Point::new(
                bounds.x + bounds.width - MARGIN - BUTTON,
                bounds.y + bounds.height - MARGIN - BUTTON,
            ),
            Size::new(BUTTON, BUTTON),
        )
    }
}

/// Maps diagram (world) coordinates into the panel and back.
#[derive(Debug, Clone, Copy)]
pub(super) struct Map {
    pub panel: Rectangle,
    world: Point,
    scale: f32,
}

impl Map {
    /// `None` without tables: there is nothing to show.
    pub(super) fn new(panel: Rectangle, content: Option<Rectangle>) -> Option<Self> {
        let content = content?;
        let scale = ((panel.width - 2.0 * INSET) / content.width.max(1.0))
            .min((panel.height - 2.0 * INSET) / content.height.max(1.0))
            .max(f32::EPSILON);
        Some(Self {
            panel,
            world: content.center(),
            scale,
        })
    }

    pub(super) fn to_panel(self, p: Point) -> Point {
        self.panel.center() + (p - self.world) * self.scale
    }

    pub(super) fn to_world(self, q: Point) -> Point {
        self.world + (q - self.panel.center()) * (1.0 / self.scale)
    }

    fn rect(self, r: Rectangle) -> Rectangle {
        let a = self.to_panel(r.position());
        Rectangle::new(a, r.size() * self.scale)
    }
}

impl Scene {
    /// Every table, padded, with `position` giving each table's current place.
    pub(super) fn content(&self, position: impl Fn(usize) -> Point) -> Option<Rectangle> {
        let mut tables = (0..self.positions.len()).map(|i| {
            let p = position(i);
            Rectangle::new(p, Size::new(WIDTH, height(self.schema.tables[i].columns.len())))
        });
        let first = tables.next()?;
        Some(tables.fold(first, |all, r| all.union(&r)).expand(40.0))
    }

    /// The diagram area the canvas shows with `pan`.
    pub(super) fn visible(&self, bounds: Rectangle, pan: Vector) -> Rectangle {
        let scale = self.scale(bounds.size());
        let top_left = self.center + (bounds.position() - bounds.center() - pan) * (1.0 / scale);
        Rectangle::new(top_left, bounds.size() * (1.0 / scale))
    }

    /// The pan that puts `target` in the middle of the canvas.
    pub(super) fn pan_to(&self, size: Size, target: Point) -> Vector {
        (self.center - target) * self.scale(size)
    }

    /// The panel's background and its tables as blocks, in panel-local coordinates.
    pub(super) fn draw_overview(&self, frame: &mut Frame, map: Map, position: impl Fn(usize) -> Point) {
        let origin = map.panel.position() - Point::ORIGIN;
        frame.fill(
            &Path::rounded_rectangle(Point::ORIGIN, map.panel.size(), 6.0.into()),
            palette::MAP.scale_alpha(0.92),
        );
        for i in 0..self.positions.len() {
            let size = Size::new(WIDTH, height(self.schema.tables[i].columns.len()));
            let block = map.rect(Rectangle::new(position(i), size));
            let color = if self.selected == Some(i) {
                ui::ACCENT.get()
            } else if self.linked[i] {
                palette::LINKED.get()
            } else {
                palette::BLOCK.get()
            };
            // At least a pixel each, so a huge schema still shows every table.
            frame.fill_rectangle(
                block.position() - origin,
                Size::new(block.width.max(1.0), block.height.max(1.0)),
                color,
            );
        }
    }
}

/// The panel frame, the visible area and the fold handle, in canvas coordinates.
pub(super) fn draw_chrome(frame: &mut Frame, map: Map, visible: Rectangle, bounds: Rectangle) {
    let panel = map.panel;
    let border = Stroke::default().with_width(1.0).with_color(palette::RULE.get());
    let view = map.rect(visible);
    // Keep the visible area inside the panel even when it reaches past the tables.
    let left = view.x.max(panel.x + 1.0);
    let top = view.y.max(panel.y + 1.0);
    let right = (view.x + view.width).min(panel.x + panel.width - 1.0);
    let bottom = (view.y + view.height).min(panel.y + panel.height - 1.0);
    if right > left && bottom > top {
        let area = Path::rectangle(Point::new(left, top), Size::new(right - left, bottom - top));
        frame.fill(&area, ui::ACCENT.scale_alpha(0.14));
        frame.stroke(
            &area,
            Stroke::default().with_width(1.5).with_color(ui::ACCENT.get()),
        );
    }
    frame.stroke(
        &Path::rounded_rectangle(panel.position(), panel.size(), 6.0.into()),
        border,
    );
    let handle = toggle(bounds, true);
    let mid = handle.center();
    frame.stroke(
        &Path::line(mid - Vector::new(5.0, 0.0), mid + Vector::new(5.0, 0.0)),
        Stroke::default().with_width(1.6).with_color(palette::KIND.get()),
    );
}

/// The folded minimap: a button with a small map glyph.
pub(super) fn draw_button(frame: &mut Frame, bounds: Rectangle) {
    let button = toggle(bounds, false);
    let shape = Path::rounded_rectangle(button.position(), button.size(), 6.0.into());
    frame.fill(&shape, palette::MAP.scale_alpha(0.92));
    frame.stroke(
        &shape,
        Stroke::default().with_width(1.0).with_color(palette::RULE.get()),
    );
    let at = button.position() + Vector::new(8.0, 9.0);
    let glyph = Stroke::default().with_width(1.4).with_color(palette::KIND.get());
    frame.stroke(&Path::rectangle(at, Size::new(14.0, 12.0)), glyph);
    frame.stroke(
        &Path::rectangle(at + Vector::new(6.0, 4.0), Size::new(6.0, 5.0)),
        glyph.with_color(ui::ACCENT.get()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use castordb_core::schema::{Entity, Link, Schema};
    use castordb_core::{ColumnInfo, TableRef};
    use std::sync::Arc;

    fn schema(tables: usize) -> Arc<Schema> {
        let column = |name: &str| ColumnInfo {
            name: name.into(),
            data_type: "INT".into(),
            primary_key: name == "id",
            nullable: false,
        };
        Arc::new(Schema {
            tables: (0..tables)
                .map(|i| Entity {
                    table: TableRef {
                        schema: None,
                        name: format!("t{i}"),
                    },
                    columns: (0..i % 7 + 1)
                        .map(|j| column(if j == 0 { "id" } else { "x" }))
                        .collect(),
                })
                .collect(),
            links: (1..tables)
                .map(|i| Link {
                    from: castordb_core::schema::Endpoint { table: i, column: 0 },
                    to: castordb_core::schema::Endpoint {
                        table: i / 2,
                        column: 0,
                    },
                })
                .collect(),
            keys: vec![],
        })
    }

    const CANVAS: Rectangle = Rectangle {
        x: 240.0,
        y: 60.0,
        width: 1200.0,
        height: 800.0,
    };

    #[test]
    fn a_large_schema_fits_the_panel_and_navigation_centers_the_target() {
        let mut scene = Scene::new(schema(600));
        let position = |i| scene.positions[i];
        let map = Map::new(panel(CANVAS), scene.content(position)).expect("tables");
        let inside = map.panel.expand(0.5);
        for &p in &scene.positions {
            assert!(inside.contains(map.to_panel(p)), "{p:?} outside the minimap");
        }
        // A point on the minimap maps back to the same place.
        let q = map.panel.center() + Vector::new(30.0, -20.0);
        let back = map.to_panel(map.to_world(q));
        assert!((back - q).x.abs() < 0.01 && (back - q).y.abs() < 0.01);

        // Zoom in, then jump to the far corner table from the minimap.
        scene.zoom(6.0, Vector::ZERO);
        let target = scene.positions[599];
        scene.pan = scene.pan_to(CANVAS.size(), target);
        let visible = scene.visible(CANVAS, scene.pan);
        assert!((visible.center() - target).x.abs() < 0.5);
        assert!((visible.center() - target).y.abs() < 0.5);
        assert!(visible.width < scene.content(|i| scene.positions[i]).expect("tables").width);
    }

    #[test]
    fn the_minimap_follows_moves_and_auto_layout_and_stays_out_of_the_export() {
        let mut scene = Scene::new(schema(12));
        let before = scene.export();
        let content = scene.content(|i| scene.positions[i]).expect("tables");
        scene.drag_by(Some(3), Vector::new(4000.0, 2500.0));
        let moved = scene.content(|i| scene.positions[i]).expect("tables");
        assert!(moved.width > content.width && moved.height > content.height);
        scene.arrange();
        assert_eq!(scene.content(|i| scene.positions[i]), Some(content));
        scene.minimap = false;
        scene.pan = Vector::new(120.0, -40.0);
        assert_eq!(
            scene.export(),
            before,
            "the export ignores the minimap and the view"
        );
    }

    #[test]
    fn a_small_schema_starts_with_the_minimap_folded() {
        assert!(!Scene::new(schema(9)).minimap);
        assert!(Scene::new(schema(10)).minimap);
    }

    #[test]
    fn without_tables_there_is_no_map_and_the_controls_stay_in_the_canvas() {
        let scene = Scene::new(schema(0));
        assert_eq!(scene.content(|i| scene.positions[i]), None);
        assert!(Map::new(panel(CANVAS), None).is_none());
        for open in [true, false] {
            let control = toggle(CANVAS, open);
            assert!(CANVAS.contains(control.position()) && CANVAS.contains(control.center()));
        }
        let tiny = Rectangle::new(Point::ORIGIN, Size::new(200.0, 120.0));
        assert!(panel(tiny).width <= 80.0 && panel(tiny).height <= 48.0);
    }
}
