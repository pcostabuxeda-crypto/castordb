//! Tab-local charts over the loaded grid. Never issue or replay SQL.
mod drawing;
#[cfg(test)]
mod tests;

use crate::app::Message;
use crate::design::{self as ui, Icon};
use crate::grid::ResultGrid;
use castordb_core::Value;
use iced::widget::{button, column, container, mouse_area, pick_list, responsive, row, space, svg, text};
use iced::{Center, Element, Fill, Task};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bars,
    Line,
    Pie,
    Scatter,
}

#[derive(Clone, PartialEq, Eq)]
struct Field(usize, String);

impl std::fmt::Display for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0 == 0 {
            f.write_str(&self.1)
        } else {
            write!(f, "{} · {}", self.0, self.1)
        }
    }
}

#[derive(Debug, Clone)]
pub enum Action {
    Open,
    Close,
    Kind(Kind),
    X(usize),
    Y(usize),
    Color(usize),
    Hover(Option<usize>),
    Export,
}

fn msg(action: Action) -> Message {
    Message::Chart(action)
}

#[derive(Clone)]
struct Datum {
    label: String,
    x: f64,
    y: f64,
}

pub struct Chart {
    fields: Vec<Field>,
    x: usize,
    y: usize,
    kind: Kind,
    color: usize,
    hover: Option<usize>,
    data: Vec<Datum>,
    note: String,
    error: Option<&'static str>,
}

fn number(value: &Value) -> Option<f64> {
    let n = match value {
        Value::Int(i) => *i as f64,
        Value::Float(f) => *f,
        Value::Text(s) if s.len() <= 128 => s.trim().parse().ok()?,
        _ => return None,
    };
    n.is_finite().then_some(n)
}

impl Chart {
    pub fn new(grid: &ResultGrid) -> Option<Self> {
        if grid.columns().is_empty() || grid.visible_count() == 0 {
            return None;
        }
        let mut fields = vec![Field(0, "Row number".into())];
        fields.extend(
            grid.columns()
                .iter()
                .enumerate()
                .map(|(i, c)| Field(i + 1, drawing::short(&c.name, 32))),
        );
        // Prefer a measure after the first column, which often holds a label or ID.
        let y = (2..fields.len())
            .chain([1])
            .find(|i| {
                grid.visible_rows()
                    .take(50)
                    .any(|row| row.get(i - 1).and_then(number).is_some())
            })
            .unwrap_or(1);
        let mut chart = Self {
            fields,
            x: if y == 1 { 0 } else { 1 },
            y,
            kind: Kind::Bars,
            color: 0,
            hover: None,
            data: vec![],
            note: String::new(),
            error: None,
        };
        chart.refresh(grid);
        Some(chart)
    }

    fn refresh(&mut self, grid: &ResultGrid) {
        self.hover = None;
        self.data.clear();
        self.error = None;
        let limit = match self.kind {
            Kind::Bars => 50,
            Kind::Line | Kind::Scatter => 1000,
            Kind::Pie => 12,
        };
        let total = grid.visible_count();
        let scanned = total.min(limit);
        for (i, row) in grid.visible_rows().take(scanned).enumerate() {
            let Some(y) = row.get(self.y - 1).and_then(number) else {
                continue;
            };
            let (label, x) = match self.x.checked_sub(1).and_then(|col| row.get(col)) {
                None => ((i + 1).to_string(), (i + 1) as f64),
                Some(v) if self.kind == Kind::Scatter => {
                    let Some(x) = number(v) else { continue };
                    (drawing::format_number(x), x)
                }
                Some(v) => (v.preview(48).into_owned(), (i + 1) as f64),
            };
            self.data.push(Datum { label, x, y });
        }
        let count = self.data.len();
        self.note = format!("{count} plotted  ·  {total} visible rows");
        if total > limit {
            self.note.push_str(&format!("  ·  first {limit} only"));
        }
        if scanned > count {
            self.note.push_str(&format!("  ·  {} skipped", scanned - count));
        }
        if grid.has_more() {
            self.note.push_str("  ·  more available");
        } else if !grid.is_complete() {
            self.note.push_str("  ·  partial result");
        }
        if self.kind == Kind::Pie && (total > limit || !grid.is_complete()) {
            self.error = Some("Group or filter to 12 rows or fewer and load all rows for a pie chart.");
        } else if self.data.is_empty() {
            self.error = Some(if self.kind == Kind::Scatter {
                "Choose numeric X and Y columns, or use row number for X."
            } else {
                "Choose a Y column containing numeric values."
            });
        } else if self.kind == Kind::Pie
            && (count != scanned
                || self.data.iter().any(|d| d.y < 0.0)
                || self.data.iter().all(|d| d.y == 0.0))
        {
            self.error = Some("Pie charts need non-negative numbers for every row and a positive total.");
        }
        if self.error.is_some() {
            self.note = format!("{total} visible rows");
        }
    }

    pub fn update(&mut self, action: Action, grid: &ResultGrid) -> Task<Message> {
        match action {
            Action::Kind(k) => self.kind = k,
            Action::X(i) if i < self.fields.len() => self.x = i,
            Action::Y(i) if (1..self.fields.len()).contains(&i) => self.y = i,
            Action::Color(i) if i < 4 => self.color = i,
            Action::Hover(i) => {
                self.hover = i;
                return Task::none();
            }
            Action::Export if self.error.is_none() => {
                let art = self.draw(1440.0, 810.0, None).0;
                return Task::perform(
                    async move {
                        let Some(file) = rfd::AsyncFileDialog::new()
                            .set_title("Export chart")
                            .add_filter("PNG", &["png"])
                            .set_file_name("chart.png")
                            .save_file()
                            .await
                        else {
                            return Ok(None);
                        };
                        let path = file.path().to_owned();
                        tokio::task::spawn_blocking(move || {
                            std::fs::write(&path, drawing::png(&art)?).map_err(|e| e.to_string())?;
                            Ok(Some(path.display().to_string()))
                        })
                        .await
                        .map_err(|e| e.to_string())?
                    },
                    Message::ChartSaved,
                );
            }
            _ => return Task::none(),
        }
        self.refresh(grid);
        Task::none()
    }

    pub fn view(&self) -> Element<'_, Message> {
        let mut toolbar = row![
            ui::action(Icon::Table, "Table", msg(Action::Close)).style(ui::secondary),
            space().width(Fill),
        ]
        .align_y(Center)
        .spacing(4);
        for (kind, name) in [
            (Kind::Bars, "Bars"),
            (Kind::Line, "Line"),
            (Kind::Pie, "Pie"),
            (Kind::Scatter, "Scatter"),
        ] {
            toolbar = toolbar.push(
                button(text(name).size(13))
                    .padding([7, 10])
                    .style(if self.kind == kind {
                        ui::selected
                    } else {
                        ui::quiet
                    })
                    .on_press(msg(Action::Kind(kind))),
            );
        }
        toolbar = toolbar.push(space().width(Fill)).push(
            ui::action(Icon::Download, "Export PNG", msg(Action::Export))
                .style(ui::secondary)
                .on_press_maybe(self.error.is_none().then_some(msg(Action::Export))),
        );
        let mut fields = row![
            ui::heading("X"),
            pick_list(&self.fields[..], Some(&self.fields[self.x]), |f| msg(Action::X(
                f.0
            )))
            .text_size(13)
            .padding(7)
            .width(Fill),
            ui::heading("Y"),
            pick_list(&self.fields[1..], Some(&self.fields[self.y]), |f| msg(Action::Y(
                f.0
            )))
            .text_size(13)
            .padding(7)
            .width(Fill),
        ]
        .align_y(Center)
        .spacing(10);
        for (i, color) in [ui::ACCENT, ui::BLUE, ui::ORANGE, ui::RED]
            .into_iter()
            .enumerate()
        {
            fields = fields.push(
                button(
                    text(if i == self.color { "◉" } else { "●" })
                        .size(17)
                        .color(color),
                )
                .padding([3, 5])
                .style(if i == self.color { ui::secondary } else { ui::quiet })
                .on_press(msg(Action::Color(i))),
            );
        }
        let body: Element<'_, Message> = if let Some(error) = self.error {
            container(text(error).size(15).color(ui::SOFT))
                .padding(18)
                .center(Fill)
                .into()
        } else {
            responsive(move |size| {
                let (art, hits) = self.draw(size.width.max(320.0), size.height.max(220.0), self.hover);
                let image = svg(svg::Handle::from_memory(art.into_bytes()))
                    .width(Fill)
                    .height(Fill);
                mouse_area(image)
                    .on_move(move |p| msg(Action::Hover(hits.iter().rposition(|h| h.contains(p)))))
                    .on_exit(msg(Action::Hover(None)))
                    .into()
            })
            .into()
        };
        column![
            container(toolbar).padding([10, 14]).width(Fill),
            ui::divider(),
            container(fields)
                .padding([12, 18])
                .width(Fill)
                .style(ui::surface(ui::PANEL)),
            body,
            container(
                text("Hover for values   ·   Esc to return to the table")
                    .size(12)
                    .color(ui::MUTED)
            )
            .padding([8, 18])
        ]
        .height(Fill)
        .width(Fill)
        .into()
    }
}
