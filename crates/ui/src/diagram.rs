//! Interactive schema map. Only metadata crosses the engine boundary.
mod drawing;
mod minimap;
mod viewport;

pub use drawing::label;

use castordb_core::schema::Schema;
use iced::widget::{button, canvas, column, container, row, scrollable, space, text, text_input, Column};
use iced::{Center, Element, Fill, Point, Size, Task, Vector};
use std::sync::Arc;

use crate::app::Message;
use crate::design::{self as ui, Icon};

const WIDTH: f32 = 268.0;
const HEADER: f32 = 43.0;
const ROW: f32 = 26.0;

#[derive(Debug, Clone)]
pub enum Action {
    Open,
    Close,
    Search(String),
    Focus(usize),
    Zoom(f32),
    Wheel(f32, Vector),
    Fit,
    Arrange,
    Select(Option<usize>),
    Dragged(Option<usize>, Vector),
    /// Opens or folds the minimap.
    Minimap(bool),
    /// Moves the view to a pan chosen on the minimap.
    PanTo(Vector),
    Export,
    Saved(u64, Result<Option<String>, String>),
}

fn msg(action: Action) -> Message {
    Message::Diagram(action)
}

pub struct Diagram {
    pub id: u64,
    scene: Option<Scene>,
    error: Option<String>,
    search: String,
    notice: Option<String>,
    exporting: bool,
}

struct Scene {
    schema: Arc<Schema>,
    positions: Vec<Point>,
    selected: Option<usize>,
    center: Point,
    extent: Size,
    zoom: f32,
    pan: Vector,
    backdrop: canvas::Cache,
    cards: Vec<canvas::Cache>,
    linked: Vec<bool>,
    foreign: Vec<Vec<bool>>,
    minimap: bool,
    /// Table blocks of the minimap; redrawn only when tables move or the selection changes.
    overview: canvas::Cache,
}

fn height(columns: usize) -> f32 {
    HEADER + columns as f32 * ROW + 10.0
}

impl Scene {
    fn new(schema: Arc<Schema>) -> Self {
        let group = canvas::Group::unique();
        let mut foreign: Vec<_> = schema
            .tables
            .iter()
            .map(|t| vec![false; t.columns.len()])
            .collect();
        for link in &schema.links {
            foreign[link.from.table][link.from.column] = true;
        }
        let mut scene = Self {
            cards: schema
                .tables
                .iter()
                .map(|_| canvas::Cache::with_group(group))
                .collect(),
            linked: vec![false; schema.tables.len()],
            foreign,
            backdrop: canvas::Cache::new(),
            minimap: true,
            overview: canvas::Cache::new(),
            schema,
            positions: vec![],
            selected: None,
            center: Point::ORIGIN,
            extent: Size::ZERO,
            zoom: 1.0,
            pan: Vector::ZERO,
        };
        scene.arrange();
        scene
    }

    fn arrange(&mut self) {
        // Keep connected tables close by walking each component in order.
        let n = self.schema.tables.len();
        let mut adjacent = vec![vec![]; n];
        for link in &self.schema.links {
            adjacent[link.from.table].push(link.to.table);
            adjacent[link.to.table].push(link.from.table);
        }
        let mut seen = vec![false; n];
        let mut order = Vec::new();
        for root in 0..n {
            if seen[root] {
                continue;
            }
            let mut queue = std::collections::VecDeque::from([root]);
            while let Some(i) = queue.pop_front() {
                if std::mem::replace(&mut seen[i], true) {
                    continue;
                }
                order.push(i);
                queue.extend(&adjacent[i]);
            }
        }
        self.positions.resize(n, Point::ORIGIN);
        let columns = (n as f32).sqrt().ceil().max(1.0) as usize;
        let mut y = 0.0;
        for (r, group) in order.chunks(columns).enumerate() {
            let mut tallest: f32 = 0.0;
            for (j, &i) in group.iter().enumerate() {
                let col = if r % 2 == 0 { j } else { columns - j - 1 };
                self.positions[i] = Point::new(col as f32 * (WIDTH + 116.0), y);
                tallest = tallest.max(height(self.schema.tables[i].columns.len()));
            }
            y += tallest + 64.0;
        }
        self.overview.clear();
        self.fit();
    }

    fn bounds(&self) -> (Point, Size) {
        let mut min = Point::new(f32::MAX, f32::MAX);
        let mut max = Point::new(f32::MIN, f32::MIN);
        for (i, p) in self.positions.iter().enumerate() {
            min.x = min.x.min(p.x);
            min.y = min.y.min(p.y);
            max.x = max.x.max(p.x + WIDTH);
            max.y = max.y.max(p.y + height(self.schema.tables[i].columns.len()));
        }
        (
            Point::new((min.x + max.x) / 2.0, (min.y + max.y) / 2.0),
            Size::new(max.x - min.x + 144.0, max.y - min.y + 60.0),
        )
    }

    fn fit(&mut self) {
        (self.center, self.extent) = self.bounds();
        self.zoom = 1.0;
        self.pan = Vector::ZERO;
    }

    fn scale(&self, size: Size) -> f32 {
        (size.width / self.extent.width)
            .min(size.height / self.extent.height)
            .clamp(0.01, 1.35)
            * self.zoom
    }

    fn focus(&mut self, i: usize) {
        if let Some(&p) = self.positions.get(i) {
            self.select(Some(i));
            self.pan = Vector::ZERO;
            self.center = p + Vector::new(WIDTH / 2.0, height(self.schema.tables[i].columns.len()) / 2.0);
            self.zoom = (self.extent.width / 880.0)
                .max(self.extent.height / 640.0)
                .max(1.0);
        }
    }

    fn zoom(&mut self, factor: f32, anchor: Vector) {
        let old = self.zoom;
        self.zoom = (old * factor).clamp(0.25, 200.0);
        self.pan = anchor + (self.pan - anchor) * (self.zoom / old);
    }

    fn select(&mut self, selected: Option<usize>) {
        if self.selected == selected {
            return;
        }
        self.selected = selected;
        self.linked.fill(false);
        for link in &self.schema.links {
            if Some(link.from.table) == selected || Some(link.to.table) == selected {
                self.linked[link.from.table] = true;
                self.linked[link.to.table] = true;
            }
        }
        for card in &self.cards {
            card.clear();
        }
        self.overview.clear();
    }

    fn hit(&self, size: Size, cursor: Point) -> Option<usize> {
        let world = self.center
            + (cursor - Point::new(size.width / 2.0, size.height / 2.0) - self.pan)
                * (1.0 / self.scale(size));
        // Hit-test in reverse painting order, including a raised selection.
        self.selected
            .into_iter()
            .chain((0..self.positions.len()).rev())
            .find(|&i| {
                let d = world - self.positions[i];
                (0.0..=WIDTH).contains(&d.x)
                    && (0.0..=height(self.schema.tables[i].columns.len())).contains(&d.y)
            })
    }

    fn drag_by(&mut self, table: Option<usize>, delta: Vector) {
        if let Some(i) = table {
            self.positions[i] += delta;
            self.overview.clear();
        } else {
            self.pan += delta;
        }
    }
}

impl Diagram {
    pub fn loading(id: u64) -> Self {
        Self {
            id,
            scene: None,
            error: None,
            search: String::new(),
            notice: None,
            exporting: false,
        }
    }

    pub fn loaded(&mut self, result: Result<Arc<Schema>, String>) {
        match result {
            Ok(schema) if schema.tables.is_empty() => {
                self.error = Some("No accessible tables in this database.".into())
            }
            Ok(schema) => self.scene = Some(Scene::new(schema)),
            Err(error) => self.error = Some(error),
        }
    }

    pub fn update(&mut self, action: Action) -> Task<Message> {
        let Some(scene) = &mut self.scene else {
            return Task::none();
        };
        match action {
            Action::Search(s) => {
                self.search = s;
                let needle = self.search.trim().to_lowercase();
                if needle.is_empty() {
                    scene.select(None);
                    scene.fit();
                } else if let Some(i) = scene
                    .schema
                    .tables
                    .iter()
                    .position(|t| t.table.display_name().to_lowercase().contains(&needle))
                {
                    scene.focus(i);
                } else {
                    scene.select(None);
                }
            }
            Action::Focus(i) => scene.focus(i),
            Action::Zoom(z) => scene.zoom(z, Vector::ZERO),
            Action::Wheel(z, anchor) => scene.zoom(z, anchor),
            Action::Fit => scene.fit(),
            Action::Arrange => scene.arrange(),
            Action::Select(table) => scene.select(table),
            Action::Dragged(table, delta) => scene.drag_by(table, delta),
            Action::Minimap(open) => scene.minimap = open,
            Action::PanTo(pan) => scene.pan = pan,
            Action::Export if !self.exporting => {
                self.exporting = true;
                self.notice = None;
                let id = self.id;
                let source = scene.export();
                return Task::perform(
                    async move {
                        let Some(file) = rfd::AsyncFileDialog::new()
                            .set_title("Export schema diagram")
                            .add_filter("SVG", &["svg"])
                            .set_file_name("schema.svg")
                            .save_file()
                            .await
                        else {
                            return Ok(None);
                        };
                        let path = file.path().to_owned();
                        let name = path.display().to_string();
                        tokio::fs::write(path, source).await.map_err(|e| e.to_string())?;
                        Ok(Some(format!("Saved {name}")))
                    },
                    move |result| msg(Action::Saved(id, result)),
                );
            }
            Action::Saved(id, result) if self.id == id => {
                self.exporting = false;
                self.notice = result.unwrap_or_else(|e| Some(format!("Export failed. {e}")));
            }
            _ => {}
        }
        Task::none()
    }

    pub fn view(&self) -> Element<'_, Message> {
        let mut bar = row![
            Icon::Diagram.draw(20.0, ui::ACCENT),
            text("Schema diagram").font(ui::BOLD).size(17),
            space().width(Fill)
        ]
        .align_y(Center)
        .spacing(10);
        let mut body: Element<'_, Message> =
            container(text(self.error.as_deref().unwrap_or("Loading tables and keys…")).color(ui::SOFT))
                .center(Fill)
                .into();
        if let Some(scene) = &self.scene {
            bar = bar
                .push(ui::action(Icon::Refresh, "Auto layout", msg(Action::Arrange)))
                .push(
                    button(text("−").size(17))
                        .style(ui::secondary)
                        .on_press(msg(Action::Zoom(0.8))),
                )
                .push(
                    button(text("Fit").size(13))
                        .style(ui::quiet)
                        .on_press(msg(Action::Fit)),
                )
                .push(
                    button(text("+").size(17))
                        .style(ui::secondary)
                        .on_press(msg(Action::Zoom(1.25))),
                )
                .push(
                    ui::action(
                        Icon::Download,
                        if self.exporting { "Saving…" } else { "Export SVG" },
                        msg(Action::Export),
                    )
                    .style(ui::secondary),
                );
            let needle = self.search.trim().to_lowercase();
            let mut list = Column::new().spacing(4);
            let mut found = false;
            for (i, t) in scene.schema.tables.iter().enumerate() {
                let name = t.table.display_name();
                if !name.to_lowercase().contains(&needle) {
                    continue;
                }
                found = true;
                let active = scene.selected == Some(i);
                list = list.push(
                    button(
                        row![
                            Icon::Table.draw(15.0, if active { ui::ACCENT } else { ui::BLUE }),
                            text(name).size(13).width(Fill),
                            text(t.columns.len().to_string()).size(12).color(ui::MUTED)
                        ]
                        .spacing(8)
                        .align_y(Center),
                    )
                    .width(Fill)
                    .padding(8)
                    .style(if active { ui::selected } else { ui::quiet })
                    .on_press(msg(Action::Focus(i))),
                );
            }
            if !found {
                list = list.push(text("No matching tables").size(13).color(ui::MUTED));
            }
            let panel = container(
                column![
                    ui::heading("TABLES"),
                    text_input("Find a table…", &self.search)
                        .on_input(|s| msg(Action::Search(s)))
                        .style(ui::input)
                        .size(13)
                        .padding(9),
                    scrollable(list).height(Fill),
                    ui::divider(),
                    text("PK    Primary key").size(13).color(ui::ORANGE),
                    text("FK    Foreign key").size(13).color(ui::ACCENT),
                    text(format!(
                        "{} tables  ·  {} links",
                        scene.schema.tables.len(),
                        scene.schema.links.len()
                    ))
                    .size(13)
                    .color(ui::SOFT),
                ]
                .spacing(13),
            )
            .padding(16)
            .width(229)
            .height(Fill)
            .style(ui::surface(ui::PANEL));
            let canvas = Element::new(scene);
            let note = self
                .notice
                .as_deref()
                .unwrap_or("Drag a table to move it  ·  Drag the background to pan  ·  Scroll to zoom  ·  Click or drag the minimap to move around");
            body = row![
                panel,
                column![
                    canvas,
                    container(text(note).size(12).color(ui::MUTED)).padding([9, 16])
                ]
                .width(Fill)
            ]
            .height(Fill)
            .into();
        }
        bar = bar.push(ui::action(Icon::Close, "Close", msg(Action::Close)));
        column![
            container(bar)
                .padding([12, 16])
                .style(ui::surface(ui::PANEL))
                .width(Fill),
            ui::divider(),
            body
        ]
        .height(Fill)
        .into()
    }
}
