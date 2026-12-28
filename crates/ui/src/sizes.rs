//! Full-window list of how much each table takes, and of the unused indexes.
use crate::app::Message;
use crate::design::{self as ui, Icon};
use crate::profiling::bar;
use crate::test_data::thousands;
use castordb_core::engine::EngineHandle;
use castordb_core::sizes::{self, Index, Size, Sizes, Unused};
use castordb_core::DriverKind;
use iced::widget::{column, container, row, scrollable, space, text, Column, Row};
use iced::{Center, Element, Fill, Right, Task};

/// A longer list is slow to draw, and the largest come first.
const SHOWN: usize = 200;
const NUMBER: f32 = 96.0;

#[derive(Clone, Debug)]
pub enum Action {
    Open,
    Close,
    Refresh,
    Loaded(Result<Sizes, String>),
    /// Shows the unused indexes instead of the tables.
    Unused(bool),
}

fn msg(action: Action) -> Message {
    Message::Sizes(action)
}

pub struct View {
    kind: DriverKind,
    result: Option<Result<Sizes, String>>,
    unused: bool,
    /// Closing the view stops the queries.
    reading: Option<iced::task::Handle>,
}

impl View {
    pub fn open(engine: EngineHandle, kind: DriverKind) -> (Self, Task<Message>) {
        let mut view = Self {
            kind,
            result: None,
            unused: false,
            reading: None,
        };
        let task = view.read(engine);
        (view, task)
    }

    fn read(&mut self, engine: EngineHandle) -> Task<Message> {
        let (task, handle) = Task::perform(sizes::read(engine, self.kind), |result| {
            msg(Action::Loaded(result.map_err(|error| error.to_string())))
        })
        .abortable();
        self.reading = Some(handle.abort_on_drop());
        task
    }

    pub fn update(&mut self, action: Action, engine: EngineHandle) -> Task<Message> {
        match action {
            Action::Refresh if self.reading.is_none() => return self.read(engine),
            Action::Loaded(result) => {
                self.reading = None;
                self.result = Some(result);
            }
            Action::Unused(unused) => self.unused = unused,
            Action::Open | Action::Close | Action::Refresh => {}
        }
        Task::none()
    }

    pub fn view(&self) -> Element<'_, Message> {
        let mut bar = row![
            Icon::Chart.draw(20.0, ui::ACCENT),
            text("Table sizes").font(ui::BOLD).size(17),
        ]
        .align_y(Center)
        .spacing(10);
        if let Some(Ok(sizes)) = &self.result {
            let total = sizes.tables.iter().filter_map(Size::total).sum();
            bar = bar.push(text(bytes(total)).size(15).color(ui::SOFT));
            if let Some(unused) = &sizes.unused {
                let count = match unused {
                    Ok(unused) => format!("Unused indexes  {}", unused.indexes.len()),
                    Err(_) => "Unused indexes".into(),
                };
                let tab = |label: String, unused: bool| {
                    iced::widget::button(text(label).size(13))
                        .padding([6, 11])
                        .style(if self.unused == unused {
                            ui::selected
                        } else {
                            ui::quiet
                        })
                        .on_press(msg(Action::Unused(unused)))
                };
                bar = bar
                    .push(space().width(8))
                    .push(tab(format!("Tables  {}", sizes.tables.len()), false))
                    .push(tab(count, true));
            }
        }
        bar = bar.push(space().width(Fill));
        if self.reading.is_some() && self.result.is_some() {
            bar = bar.push(text("Reading…").size(13).color(ui::SOFT));
        }
        bar = bar
            .push(ui::action(Icon::Refresh, "Refresh", msg(Action::Refresh)).style(ui::secondary))
            .push(ui::action(Icon::Close, "Close", msg(Action::Close)));
        let body = match &self.result {
            None => note("Measuring the tables…".into()),
            Some(Err(error)) => note(error.clone()),
            Some(Ok(sizes)) => match &sizes.unused {
                Some(unused) if self.unused => self.indexes(unused),
                _ if sizes.tables.is_empty() => note("There are no tables to measure.".into()),
                _ => tables(&sizes.tables),
            },
        };
        column![
            container(bar)
                .padding([12, 16])
                .style(ui::surface(ui::PANEL))
                .width(Fill),
            ui::divider(),
            container(body).height(Fill),
            ui::divider(),
            container(text(self.footer()).size(12).color(ui::MUTED)).padding([9, 16]),
        ]
        .height(Fill)
        .into()
    }

    fn footer(&self) -> &'static str {
        if self.unused {
            return match self.kind {
                DriverKind::Oracle => {
                    "Oracle samples the use of indexes and saves it every 15 minutes, so one that is read \
                     now and then can appear here. Indexes on foreign keys are left out."
                }
                DriverKind::MySql => {
                    "Primary keys, unique indexes and the ones on foreign keys are left out."
                }
                _ => "Primary keys and unique indexes are left out.",
            };
        }
        match self.kind {
            DriverKind::Sqlite | DriverKind::LibSql => {
                "Measured by reading the whole file, so a large one takes a while. Free pages are not counted."
            }
            DriverKind::Postgres => "Data includes long values stored apart (TOAST). Rows are an estimate.",
            DriverKind::MySql => {
                "All numbers are estimates. MySQL 8 updates them once a day, or when you run ANALYZE TABLE."
            }
            DriverKind::SqlServer => "Includes the space reserved for each table that is still empty.",
            DriverKind::Oracle => "Only your own tables. Rows are from the last time their statistics were gathered.",
            DriverKind::ClickHouse => "Compressed size of the tables of this database.",
            DriverKind::DuckDb => {
                "Rows are an estimate. Tables without a size are in memory, or wait for the next CHECKPOINT. \
                 The space of indexes is not counted."
            }
        }
    }

    fn indexes<'a>(&'a self, unused: &'a Result<Unused, String>) -> Element<'a, Message> {
        let unused = match unused {
            Ok(unused) => unused,
            Err(error) => {
                let permission = match self.kind {
                    DriverKind::SqlServer => " Your user may need the VIEW SERVER STATE permission.",
                    DriverKind::Oracle => " Your user may need the SELECT_CATALOG_ROLE role.",
                    _ => "",
                };
                return note(format!("{error}{permission}"));
            }
        };
        // Some engines answer with words, like "the database was created".
        let mut since = unused.since.clone();
        if since.starts_with(|first: char| first.is_ascii_digit()) {
            since.push_str(" (server time)");
        }
        if unused.indexes.is_empty() {
            return note(format!("No unused indexes since {since}."));
        }
        let warning = format!(
            "No query has read these since {since}. Before you drop one, think of \
             the reports that run once a month and of the replicas, which count on their own."
        );
        let line = |index: &'a Index| {
            line(row![
                cell(index.name.clone()),
                cell(index.table.display_name()),
                number(index.bytes.map(bytes)),
            ])
        };
        let head = line_head(row![
            ui::heading("INDEX").width(Fill),
            ui::heading("TABLE").width(Fill),
            ui::heading("SIZE").width(NUMBER).align_x(Right),
        ]);
        list(
            Column::new()
                .push(container(text(warning).size(13).color(ui::SOFT)).padding([0, 10]))
                .push(space().height(8))
                .push(head)
                .extend(unused.indexes.iter().take(SHOWN).map(line)),
            unused.indexes.len(),
        )
    }
}

fn tables(tables: &[Size]) -> Element<'_, Message> {
    // Whole KiB, to fit in the portions of a bar.
    let scale = |size: &Size| usize::try_from(size.total().unwrap_or(0) / 1024).unwrap_or(usize::MAX);
    let peak = tables.first().map_or(0, scale).max(1);
    let head = line_head(row![
        ui::heading("TABLE").width(Fill),
        space().width(180),
        ui::heading("TOTAL").width(NUMBER).align_x(Right),
        ui::heading("DATA").width(NUMBER).align_x(Right),
        ui::heading("INDEXES").width(NUMBER).align_x(Right),
        ui::heading("ROWS").width(NUMBER + 24.0).align_x(Right),
    ]);
    let line = |size: &Size| {
        line(row![
            cell(size.table.display_name()),
            container(bar(scale(size), peak)).width(180),
            number(size.total().map(bytes)),
            number(size.data.map(bytes)),
            number(size.indexes.map(bytes)),
            number(size.rows.map(thousands)).width(NUMBER + 24.0),
        ])
    };
    list(
        Column::new()
            .push(head)
            .extend(tables.iter().take(SHOWN).map(line)),
        tables.len(),
    )
}

fn list(lines: Column<'_, Message>, total: usize) -> Element<'_, Message> {
    let more = (total > SHOWN).then(|| {
        let rest = format!("And {} smaller ones.", thousands((total - SHOWN) as u64));
        container(text(rest).size(13).color(ui::SOFT)).padding([8, 10])
    });
    scrollable(container(lines.push(more).max_width(1200)).padding(16))
        .width(Fill)
        .height(Fill)
        .into()
}

fn line_head(cells: Row<'_, Message>) -> Element<'_, Message> {
    container(cells.spacing(14)).padding([6, 10]).into()
}

fn line(cells: Row<'_, Message>) -> Element<'_, Message> {
    column![
        ui::divider(),
        container(cells.spacing(14).align_y(Center)).padding([8, 10])
    ]
    .into()
}

fn cell(label: String) -> Element<'static, Message> {
    let wrapping = text::Wrapping::WordOrGlyph;
    text(label).size(13).wrapping(wrapping).width(Fill).into()
}

/// A dash is a number the engine does not give.
fn number(value: Option<String>) -> iced::widget::Text<'static> {
    let color = if value.is_some() { ui::TEXT } else { ui::MUTED };
    text(value.unwrap_or_else(|| "–".into()))
        .size(13)
        .color(color)
        .width(NUMBER)
        .align_x(Right)
}

fn note(label: String) -> Element<'static, Message> {
    container(text(label).color(ui::SOFT))
        .center(Fill)
        .padding(24)
        .into()
}

fn bytes(count: u64) -> String {
    let mut size = count as f64;
    let mut unit = "B";
    for next in ["KiB", "MiB", "GiB", "TiB"] {
        // Not 1024: it would round to "1024.0 KiB".
        if size < 1023.95 {
            break;
        }
        size /= 1024.0;
        unit = next;
    }
    if unit == "B" {
        format!("{count} B")
    } else {
        format!("{size:.1} {unit}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_use_the_unit_that_fits() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1_023), "1023 B");
        assert_eq!(bytes(1_536), "1.5 KiB");
        assert_eq!(bytes(1_048_575), "1.0 MiB");
        assert_eq!(bytes(5 << 30), "5.0 GiB");
        assert_eq!(bytes(3 << 50), "3072.0 TiB");
    }
}
