//! Interactive schema map. Only metadata crosses the engine boundary.
mod drawing;

use castordb_core::schema::Schema;
use iced::widget::{
    button, column, container, mouse_area, responsive, row, scrollable, space, svg, text, text_input, Column,
};
use iced::{mouse, Center, Element, Fill, Point, Size, Task, Vector};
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
    Wheel(f32, Size),
    Fit,
    Arrange,
    Move(Point),
    Start(Size),
    End,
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
    cursor: Point,
    drag: Option<f32>,
}

fn height(columns: usize) -> f32 {
    HEADER + columns as f32 * ROW + 10.0
}

impl Scene {
    fn new(schema: Arc<Schema>) -> Self {
        let mut scene = Self {
            schema,
            positions: vec![],
            selected: None,
            center: Point::ORIGIN,
            extent: Size::ZERO,
            zoom: 1.0,
            pan: Vector::ZERO,
            cursor: Point::ORIGIN,
            drag: None,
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
        if let Some(p) = self.positions.get(i) {
            self.selected = Some(i);
            self.pan = Vector::ZERO;
            self.center = *p + Vector::new(WIDTH / 2.0, height(self.schema.tables[i].columns.len()) / 2.0);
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

    fn press(&mut self, size: Size) {
        let scale = self.scale(size);
        let world = self.center
            + (self.cursor - Point::new(size.width / 2.0, size.height / 2.0) - self.pan) * (1.0 / scale);
        self.selected = self.positions.iter().enumerate().rev().find_map(|(i, p)| {
            let d = world - *p;
            ((0.0..=WIDTH).contains(&d.x)
                && (0.0..=height(self.schema.tables[i].columns.len())).contains(&d.y))
            .then_some(i)
        });
        self.drag = Some(scale);
    }

    fn motion(&mut self, p: Point) {
        if let Some(scale) = self.drag {
            let delta = p - self.cursor;
            if let Some(i) = self.selected {
                self.positions[i] += delta * (1.0 / scale);
            } else {
                self.pan += delta;
            }
        }
        self.cursor = p;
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
                    scene.selected = None;
                    scene.fit();
                } else if let Some(i) = scene
                    .schema
                    .tables
                    .iter()
                    .position(|t| t.table.display_name().to_lowercase().contains(&needle))
                {
                    scene.focus(i);
                } else {
                    scene.selected = None;
                }
            }
            Action::Focus(i) => scene.focus(i),
            Action::Zoom(z) => scene.zoom(z, Vector::ZERO),
            Action::Wheel(z, size) => {
                scene.zoom(z, scene.cursor - Point::new(size.width / 2.0, size.height / 2.0))
            }
            Action::Fit => scene.fit(),
            Action::Arrange => scene.arrange(),
            Action::Move(p) => scene.motion(p),
            Action::Start(size) => scene.press(size),
            Action::End => scene.drag = None,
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
            let canvas = responsive(move |size| {
                let art = svg(svg::Handle::from_memory(scene.render(size).into_bytes()))
                    .width(Fill)
                    .height(Fill);
                mouse_area(art)
                    .on_move(|p| msg(Action::Move(p)))
                    .on_press(msg(Action::Start(size)))
                    .on_exit(msg(Action::End))
                    .on_release(msg(Action::End))
                    .on_scroll(move |delta| {
                        let n = match delta {
                            mouse::ScrollDelta::Lines { y, .. } => y,
                            mouse::ScrollDelta::Pixels { y, .. } => y / 60.0,
                        };
                        msg(Action::Wheel(1.14_f32.powf(n.clamp(-4.0, 4.0)), size))
                    })
                    .interaction(if scene.drag.is_some() {
                        mouse::Interaction::Grabbing
                    } else {
                        mouse::Interaction::Grab
                    })
                    .into()
            });
            let note = self
                .notice
                .as_deref()
                .unwrap_or("Drag a table to move it  ·  Drag the background to pan  ·  Scroll to zoom");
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
