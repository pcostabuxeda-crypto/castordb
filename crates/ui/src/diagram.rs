//! Interactive schema map. Only metadata crosses the engine boundary.
mod drawing;
mod minimap;
mod viewport;

pub use drawing::label;
mod palette;

use castordb_core::schema::Schema;
use iced::widget::{button, canvas, column, container, row, scrollable, space, text, text_input, Column};
use iced::{Center, Element, Fill, Point, Size, Task, Vector};
use std::cell::Cell;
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
    /// Centers a table and highlights its columns that match the search.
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

/// A table that matches the search by its name or by any of its columns.
#[derive(Debug, PartialEq)]
struct Hit {
    table: usize,
    /// Matching columns, best match first. Empty without a search.
    columns: Vec<usize>,
}

/// Case-insensitive search. Lists each table once, table name matches first.
fn find(schema: &Schema, search: &str) -> Vec<Hit> {
    let needle = search.trim().to_lowercase();
    let mut hits = Vec::new();
    for (table, t) in schema.tables.iter().enumerate() {
        let named = t.table.display_name().to_lowercase().contains(&needle);
        let mut columns = Vec::new();
        if !needle.is_empty() {
            for (i, column) in t.columns.iter().enumerate() {
                let name = column.name.to_lowercase();
                if name.contains(&needle) {
                    columns.push((name != needle, i));
                }
            }
            columns.sort();
        }
        if named || !columns.is_empty() {
            let columns = columns.into_iter().map(|(_, i)| i).collect();
            hits.push((!named, Hit { table, columns }));
        }
    }
    hits.sort_by_key(|(by_column, _)| *by_column);
    hits.into_iter().map(|(_, hit)| hit).collect()
}

/// Up to this many tables fit on screen, where an open minimap would only cover one.
const SMALL: usize = 9;

struct Scene {
    schema: Arc<Schema>,
    positions: Vec<Point>,
    hits: Vec<Hit>,
    selected: Option<usize>,
    /// Highlighted columns of the selected table.
    marked: Vec<usize>,
    /// Canvas size of the last layout, so centering knows what fits on screen.
    canvas: Cell<Size>,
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
            minimap: schema.tables.len() > SMALL,
            overview: canvas::Cache::new(),
            hits: find(&schema, ""),
            schema,
            positions: vec![],
            selected: None,
            marked: vec![],
            canvas: Cell::new(Size::new(880.0, 640.0)),
            center: Point::ORIGIN,
            extent: Size::ZERO,
            zoom: 1.0,
            pan: Vector::ZERO,
        };
        scene.arrange();
        scene
    }

    fn repaint(&self) {
        self.backdrop.clear();
        self.overview.clear();
        self.cards.iter().for_each(canvas::Cache::clear);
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
            let hit = self.hits.iter().find(|hit| hit.table == i);
            let columns = hit.map_or_else(Vec::new, |hit| hit.columns.clone());
            self.pan = Vector::ZERO;
            self.zoom = (self.extent.width / 880.0)
                .max(self.extent.height / 640.0)
                .max(1.0);
            let mut y = height(self.schema.tables[i].columns.len()) / 2.0;
            if let Some(&column) = columns.first() {
                // In a table taller than the canvas, stay close enough to show the column.
                let canvas = self.canvas.get();
                let reach = (canvas.height / self.scale(canvas) / 2.0 - 2.0 * ROW).max(0.0);
                let row = HEADER + (column as f32 + 0.5) * ROW;
                y = y.clamp(row - reach, row + reach);
            }
            self.center = p + Vector::new(WIDTH / 2.0, y);
            self.highlight(Some(i), columns);
        }
    }

    fn zoom(&mut self, factor: f32, anchor: Vector) {
        let old = self.zoom;
        self.zoom = (old * factor).clamp(0.25, 200.0);
        self.pan = anchor + (self.pan - anchor) * (self.zoom / old);
    }

    fn select(&mut self, selected: Option<usize>) {
        // Pressing the selected table to drag it keeps its highlight and cached cards.
        if self.selected != selected {
            self.highlight(selected, vec![]);
        }
    }

    fn highlight(&mut self, selected: Option<usize>, marked: Vec<usize>) {
        if self.selected == selected && self.marked == marked {
            return;
        }
        self.selected = selected;
        self.marked = marked;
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
    /// Drops everything drawn with the colours of the previous theme.
    pub fn repaint(&self) {
        self.scene.iter().for_each(Scene::repaint);
    }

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
                scene.hits = find(&scene.schema, &self.search);
                // The view stays put: only choosing a result moves it.
                scene.select(None);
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
            let mut list = Column::new().spacing(4);
            for hit in &scene.hits {
                let i = hit.table;
                let t = &scene.schema.tables[i];
                let active = scene.selected == Some(i);
                let mut label = column![text(t.table.display_name()).size(13)]
                    .spacing(2)
                    .width(Fill);
                if let Some(&first) = hit.columns.first() {
                    let more = match hit.columns.len() - 1 {
                        0 => String::new(),
                        n => format!(" +{n}"),
                    };
                    label = label.push(
                        text(format!("{}{more}", t.columns[first].name))
                            .size(12)
                            .color(ui::ACCENT)
                            .wrapping(text::Wrapping::WordOrGlyph),
                    );
                }
                list = list.push(
                    button(
                        row![
                            Icon::Table.draw(15.0, if active { ui::ACCENT } else { ui::BLUE }),
                            label,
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
            if scene.hits.is_empty() {
                list = list.push(text("No matching tables or columns").size(13).color(ui::MUTED));
            }
            let panel = container(
                column![
                    ui::heading("TABLES"),
                    text_input("Find a table or column…", &self.search)
                        .on_input(|s| msg(Action::Search(s)))
                        .on_submit_maybe(scene.hits.first().map(|hit| msg(Action::Focus(hit.table))))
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
            let minimap = scene.minimap;
            let canvas = Element::new(scene);
            let note = self
                .notice
                .as_deref()
                .unwrap_or(if minimap {
                    "Drag a table to move it  ·  Drag the background to pan  ·  Scroll to zoom  ·  Click or drag the minimap to move around"
                } else {
                    "Drag a table to move it  ·  Drag the background to pan  ·  Scroll to zoom"
                });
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

#[cfg(test)]
mod tests {
    use super::*;
    use castordb_core::{schema::Entity, ColumnInfo, TableRef};

    fn diagram(tables: &[(&str, &[&str])]) -> Diagram {
        let tables = tables
            .iter()
            .map(|(name, columns)| Entity {
                table: TableRef {
                    schema: None,
                    name: (*name).into(),
                },
                columns: columns
                    .iter()
                    .map(|name| ColumnInfo {
                        name: (*name).into(),
                        data_type: "INT".into(),
                        primary_key: false,
                        nullable: false,
                    })
                    .collect(),
            })
            .collect();
        let mut diagram = Diagram::loading(1);
        diagram.loaded(Ok(Arc::new(Schema {
            tables,
            links: vec![],
            keys: vec![],
        })));
        diagram
    }

    fn hits(diagram: &Diagram) -> Vec<(usize, Vec<usize>)> {
        let scene = diagram.scene.as_ref().expect("scene");
        scene
            .hits
            .iter()
            .map(|hit| (hit.table, hit.columns.clone()))
            .collect()
    }

    #[test]
    fn search_lists_each_table_once_with_its_matching_columns() {
        let mut diagram = diagram(&[
            ("orders", &["id", "billing_customer_id", "Customer_ID"]),
            ("invoices", &["id", "CUSTOMER_ID"]),
            ("customers", &["id", "ADREÇA"]),
        ]);
        assert_eq!(hits(&diagram), [(0, vec![]), (1, vec![]), (2, vec![])]);
        let mut search = |text: &str| {
            let _ = diagram.update(Action::Search(text.into()));
            hits(&diagram)
        };
        // The exact name comes before a longer one in the same table.
        assert_eq!(search(" customer_id "), [(0, vec![2, 1]), (1, vec![1])]);
        // Table names come before tables that only match by column.
        assert_eq!(search("CUSTOMER"), [(2, vec![]), (0, vec![1, 2]), (1, vec![1])]);
        assert_eq!(search("adreça"), [(2, vec![1])]);
        assert_eq!(search("missing"), []);
        assert_eq!(search("  ").len(), 3);
    }

    #[test]
    fn clearing_the_search_only_removes_the_highlight() {
        let mut diagram = diagram(&[("orders", &["id", "customer_id"]), ("customers", &["id"])]);
        let plain = diagram.scene.as_ref().expect("scene").export();
        let _ = diagram.update(Action::Search("customer_id".into()));
        let _ = diagram.update(Action::Focus(0));
        {
            let scene = diagram.scene.as_ref().expect("scene");
            assert_eq!((scene.selected, scene.marked.as_slice()), (Some(0), &[1][..]));
            let middle = scene.positions[0] + Vector::new(WIDTH / 2.0, height(2) / 2.0);
            assert_eq!(scene.center, middle);
            assert_eq!(scene.export(), plain, "the export has no search marks");
        }
        // Pressing the table to drag it keeps the highlight.
        let _ = diagram.update(Action::Select(Some(0)));
        let _ = diagram.update(Action::Dragged(Some(0), Vector::new(70.0, 30.0)));
        let _ = diagram.update(Action::Zoom(1.25));
        let _ = diagram.update(Action::Dragged(None, Vector::new(-15.0, 40.0)));
        let state = |diagram: &Diagram| {
            let scene = diagram.scene.as_ref().expect("scene");
            (scene.positions.clone(), scene.zoom, scene.pan, scene.center)
        };
        let before = state(&diagram);
        assert_eq!(diagram.scene.as_ref().expect("scene").marked, [1]);
        let _ = diagram.update(Action::Search(String::new()));
        assert_eq!(state(&diagram), before);
        let scene = diagram.scene.as_ref().expect("scene");
        assert_eq!((scene.selected, scene.marked.len()), (None, 0));
    }

    #[test]
    fn a_match_deep_in_a_tall_table_stays_on_screen() {
        let names: Vec<_> = (0..300).map(|i| format!("c{i}")).collect();
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        let mut diagram = diagram(&[("wide", &names)]);
        for column in [0, 150, 299] {
            let _ = diagram.update(Action::Search(format!("c{column}")));
            let _ = diagram.update(Action::Focus(0));
            let scene = diagram.scene.as_ref().expect("scene");
            assert_eq!(scene.marked[0], column);
            let canvas = scene.canvas.get();
            let row = scene.positions[0].y + HEADER + (column as f32 + 0.5) * ROW;
            let visible = canvas.height / scene.scale(canvas) / 2.0;
            assert!((row - scene.center.y).abs() < visible - ROW, "column {column}");
        }
    }
}
