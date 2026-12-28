//! Full-window search for a value in every table of the database.
use std::sync::Arc;

use castordb_core::engine::EngineHandle;
use castordb_core::schema::Schema;
use castordb_core::{search, ColumnMeta, DriverKind, TableRef};
use iced::widget::{button, column, container, row, scrollable, space, text, text_input, Column};
use iced::{task, Center, Element, Fill, Task};

use crate::app::Message;
use crate::design::{self as ui, Icon};

pub const INPUT: &str = "value-search";
/// Longer lists are slow to draw.
const SHOWN: usize = 200;

type Counts = Result<Vec<(usize, u64)>, String>;

#[derive(Clone, Debug)]
pub enum Action {
    Open,
    Close,
    Edit(String),
    Start,
    Stop,
    /// The counts of one table, for the search with this number.
    Counted(u64, usize, Counts),
    /// Open the rows of a table that have the value in a column.
    Show(usize, usize),
}

fn msg(action: Action) -> Message {
    Message::ValueSearch(action)
}

struct Found {
    table: usize,
    columns: Vec<(usize, u64)>,
}

/// One search, running or not.
struct Run {
    /// Also the id of its schema request.
    id: u64,
    text: String,
    schema: Option<Arc<Schema>>,
    /// The table being read; the ones before it are done.
    current: usize,
    found: Vec<Found>,
    failed: Vec<(usize, String)>,
    error: Option<String>,
    task: Option<task::Handle>,
    stopped: bool,
}

#[derive(Default)]
pub struct View {
    /// Hidden while the user looks at one of its results.
    pub open: bool,
    input: String,
    run: Option<Run>,
}

/// What a result opens: the rows of `table` with `text` in one of `columns`.
pub struct Target {
    pub table: TableRef,
    pub columns: Vec<ColumnMeta>,
    pub column: usize,
    pub text: String,
}

impl View {
    pub fn edit(&mut self, input: String) {
        self.input = input;
    }

    /// The text to look for, if there is one.
    pub fn text(&self) -> Option<&str> {
        Some(self.input.trim()).filter(|text| !text.is_empty())
    }

    pub fn running(&self) -> bool {
        self.run.as_ref().is_some_and(Run::running)
    }

    /// Begins search `id`, which waits for the schema requested with that id.
    pub fn start(&mut self, id: u64) {
        self.stop();
        self.run = self.text().map(|text| Run {
            id,
            text: text.into(),
            schema: None,
            current: 0,
            found: Vec::new(),
            failed: Vec::new(),
            error: None,
            task: None,
            stopped: false,
        });
    }

    pub fn stop(&mut self) {
        if let Some(run) = self.run.as_mut().filter(|run| run.running()) {
            run.stopped = true;
            if let Some(task) = run.task.take() {
                task.abort();
            }
        }
    }

    /// The schema arrived: read its first table.
    pub fn loaded(
        &mut self,
        id: u64,
        result: Result<Arc<Schema>, String>,
        engine: EngineHandle,
        kind: DriverKind,
    ) -> Task<Message> {
        let Some(run) = self.run.as_mut().filter(|run| run.id == id && run.running()) else {
            return Task::none();
        };
        match result {
            Ok(schema) => {
                run.schema = Some(schema);
                run.read(engine, kind)
            }
            Err(error) => {
                run.error = Some(error);
                Task::none()
            }
        }
    }

    /// Notes the counts of a table and reads the next one.
    pub fn counted(
        &mut self,
        id: u64,
        table: usize,
        counts: Counts,
        engine: EngineHandle,
        kind: DriverKind,
    ) -> Task<Message> {
        let Some(run) = self
            .run
            .as_mut()
            .filter(|run| run.id == id && run.current == table && run.running())
        else {
            return Task::none();
        };
        match counts {
            Ok(columns) if columns.is_empty() => {}
            Ok(columns) => run.found.push(Found { table, columns }),
            Err(error) => run.failed.push((table, error)),
        }
        run.current += 1;
        run.read(engine, kind)
    }

    /// Whether the schema requested with `id` is for this search only.
    pub fn waits_for(&self, id: u64) -> bool {
        self.run.as_ref().is_some_and(|run| run.id == id)
    }

    #[cfg(test)]
    pub fn schema(&self) -> Option<Arc<Schema>> {
        self.run.as_ref()?.schema.clone()
    }

    pub fn target(&self, table: usize, column: usize) -> Option<Target> {
        let run = self.run.as_ref()?;
        let entity = run.schema.as_ref()?.tables.get(table)?;
        let columns = entity.columns.iter().map(|column| ColumnMeta {
            name: column.name.clone(),
            type_name: column.data_type.clone(),
        });
        Some(Target {
            table: entity.table.clone(),
            columns: columns.collect(),
            column,
            text: run.text.clone(),
        })
    }

    pub fn view(&self) -> Element<'_, Message> {
        let bar = row![
            Icon::Search.draw(20.0, ui::ACCENT),
            text("Find a value").font(ui::BOLD).size(17),
            space().width(Fill),
            ui::action(Icon::Close, "Close", msg(Action::Close)),
        ]
        .align_y(Center)
        .spacing(10);
        let search = if self.running() {
            ui::action(Icon::Stop, "Stop", msg(Action::Stop)).style(ui::secondary)
        } else {
            button(text("Search").size(13).font(ui::BOLD))
                .padding([9, 16])
                .style(ui::primary)
                .on_press_maybe(self.text().map(|_| msg(Action::Start)))
        };
        let input = row![
            text_input("An email, a code, a name…", &self.input)
                .id(INPUT)
                .style(ui::input)
                .size(14)
                .padding(10)
                .on_input(|text| msg(Action::Edit(text)))
                .on_submit(msg(Action::Start)),
            search,
        ]
        .spacing(10)
        .align_y(Center);
        let body: Element<'_, Message> = match &self.run {
            None => note("CastorDB looks for it in every table and shows which columns have it."),
            Some(run) => run.view(),
        };
        column![
            container(bar)
                .padding([12, 16])
                .style(ui::surface(ui::PANEL))
                .width(Fill),
            ui::divider(),
            container(input).padding(16),
            container(body).height(Fill),
            ui::divider(),
            container(
                text(
                    "Finds the text inside longer values too, whatever its case. Views and binary columns \
                     are skipped. Every table is read whole, which takes a while in a big database."
                )
                .size(12)
                .color(ui::MUTED)
            )
            .padding([9, 16]),
        ]
        .height(Fill)
        .into()
    }
}

impl Run {
    fn total(&self) -> usize {
        self.schema.as_ref().map_or(0, |schema| schema.tables.len())
    }

    fn running(&self) -> bool {
        !self.stopped && self.error.is_none() && (self.schema.is_none() || self.current < self.total())
    }

    /// Reads the current table, if any is left. One at a time, so that the
    /// search does not take the server from everyone else.
    fn read(&mut self, engine: EngineHandle, kind: DriverKind) -> Task<Message> {
        self.task = None;
        let Some(entity) = self
            .schema
            .as_ref()
            .and_then(|schema| schema.tables.get(self.current))
        else {
            return Task::none();
        };
        let (id, table) = (self.id, self.current);
        let count = search::count(
            engine,
            kind,
            entity.table.clone(),
            entity.columns.clone(),
            self.text.clone(),
        );
        let (task, handle) = Task::perform(count, move |result| {
            let result = result.map_err(|error| error.to_string());
            msg(Action::Counted(id, table, result))
        })
        .abortable();
        self.task = Some(handle.abort_on_drop());
        task
    }

    fn name(&self, table: usize) -> String {
        self.schema
            .as_ref()
            .and_then(|schema| schema.tables.get(table))
            .map(|entity| entity.table.display_name())
            .unwrap_or_default()
    }

    fn summary(&self) -> String {
        let total = self.total();
        if self.schema.is_none() {
            return String::from(if self.stopped {
                "Stopped."
            } else {
                "Reading the list of tables…"
            });
        }
        let (text, found, done) = (&self.text, self.found.len(), self.current);
        if self.running() {
            let name = self.name(done);
            format!("“{text}” is in {found} of {done} tables so far. Reading {name}, {total} in all…")
        } else if self.stopped {
            let left = total - done;
            format!("“{text}” is in {found} of {done} tables. Stopped with {left} left to read.")
        } else {
            format!("“{text}” is in {found} of {total} tables.")
        }
    }

    fn view(&self) -> Element<'_, Message> {
        if let Some(error) = &self.error {
            return note(error);
        }
        let mut list = Column::new()
            .spacing(10)
            .padding([0, 16])
            .push(text(self.summary()).size(13).color(ui::SOFT).wrapping(WRAP));
        for found in self.found.iter().take(SHOWN) {
            list = list.push(self.card(found));
        }
        if self.found.len() > SHOWN {
            let more = self.found.len() - SHOWN;
            list = list.push(text(format!("{more} more tables. Look for something longer.")).size(13));
        }
        if !self.failed.is_empty() {
            list = list.push(ui::heading("NOT SEARCHED"));
            for (table, error) in self.failed.iter().take(SHOWN) {
                list = list.push(
                    text(format!("{}: {error}", self.name(*table)))
                        .size(12)
                        .color(ui::RED)
                        .wrapping(WRAP),
                );
            }
        }
        scrollable(list).width(Fill).height(Fill).into()
    }

    fn card<'a>(&'a self, found: &'a Found) -> Element<'a, Message> {
        let columns = self
            .schema
            .as_ref()
            .and_then(|schema| schema.tables.get(found.table))
            .map_or(&[][..], |entity| entity.columns.as_slice());
        let hits = found.columns.iter().filter_map(|&(column, count)| {
            let rows = if count == 1 { "row" } else { "rows" };
            let label = format!("{}  ·  {count} {rows}", columns.get(column)?.name);
            let show = msg(Action::Show(found.table, column));
            Some(
                button(text(label).size(13))
                    .style(ui::secondary)
                    .padding([6, 10])
                    .on_press(show)
                    .into(),
            )
        });
        container(
            column![
                row![
                    Icon::Table.draw(16.0, ui::BLUE),
                    text(self.name(found.table)).size(14).font(ui::BOLD),
                ]
                .spacing(8)
                .align_y(Center),
                iced::widget::Row::with_children(hits).spacing(8).wrap(),
            ]
            .spacing(10),
        )
        .padding(14)
        .width(Fill)
        .style(ui::frame(ui::PANEL, ui::LINE))
        .into()
    }
}

const WRAP: text::Wrapping = text::Wrapping::WordOrGlyph;

fn note(label: &str) -> Element<'_, Message> {
    container(text(label).color(ui::SOFT)).center(Fill).into()
}
