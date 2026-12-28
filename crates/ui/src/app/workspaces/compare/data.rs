//! Comparing the rows of one table from each side.
use super::super::{Action, Task};
use super::view::{cmd, color, control, divider, info, label};
use super::{Command, Comparison, Kind, State, PAGE};
use crate::design::{self as ui, Icon};
use castordb_core::diff::{self, Difference, Report, Side, SHOWN};
use castordb_core::engine::EngineHandle;
use castordb_core::schema::{Entity, Schema};
use castordb_core::sync::{self, Changes};
use castordb_core::{ColumnInfo, DriverKind, Row as DataRow, TableRef, Value};
use iced::widget::{button, column, container, pick_list, row, scrollable, text, Column, Row};
use iced::{Center, Element, Fill, Length};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum Event {
    Table(usize, Choice),
    Key(usize, bool),
    Run,
    Stop,
    Done(u64, Result<Arc<Report>, String>),
    /// Writes the SQL that gives the target the rows of the baseline.
    Script,
    Written(u64, Result<String, String>),
    /// Redraws the number of rows read so far.
    Tick,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice(pub TableRef);

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.display_name())
    }
}

/// A column that both tables have, with its position in each.
struct Common {
    at: [usize; 2],
    key: bool,
}

#[derive(Default)]
enum Progress {
    #[default]
    Idle,
    /// Dropping the handle stops the comparison and its queries.
    Running(Arc<AtomicU64>, #[allow(dead_code)] iced::task::Handle),
    Ready(Arc<Report>),
    Failed(String),
}

/// The script for the differences on screen.
#[derive(Default)]
pub(super) enum Script {
    #[default]
    None,
    /// Dropping the handle stops it, as in [`Progress::Running`].
    Writing(Arc<AtomicU64>, #[allow(dead_code)] iced::task::Handle),
    Failed(String),
}

#[derive(Default)]
pub(super) struct Data {
    tables: [Option<TableRef>; 2],
    common: Vec<Common>,
    progress: Progress,
    script: Script,
    run: u64,
}

fn find<'a>(schema: &'a Schema, table: &Option<TableRef>) -> Option<&'a Entity> {
    let table = table.as_ref()?;
    schema.tables.iter().find(|entity| entity.table == *table)
}

impl Data {
    pub(super) fn running(&self) -> bool {
        matches!(self.progress, Progress::Running(..)) || self.writing()
    }

    pub(super) fn is_script(&self, run: u64) -> bool {
        self.writing() && self.run == run
    }

    /// The name of the tab for the script.
    pub(super) fn script_title(&self) -> String {
        let table = self.tables[1].as_ref().map_or("", |table| &table.name);
        format!("Match {table}")
    }

    fn writing(&self) -> bool {
        matches!(self.script, Script::Writing(..))
    }

    #[cfg(test)]
    pub(super) fn pairs(&self) -> Vec<([usize; 2], bool)> {
        self.common.iter().map(|common| (common.at, common.key)).collect()
    }

    /// Keeps the chosen tables, but not the results, when the pair changes.
    pub(super) fn carry(self, swap: bool) -> Self {
        let mut tables = self.tables;
        if swap {
            tables.swap(0, 1);
        }
        Self {
            run: self.run,
            tables,
            ..Self::default()
        }
    }

    /// Call when the schemas arrive or a table was chosen.
    pub(super) fn match_columns(&mut self, schemas: &[Arc<Schema>; 2]) {
        self.reset();
        self.common.clear();
        for (table, schema) in self.tables.iter_mut().zip(schemas) {
            if find(schema, table).is_none() {
                *table = None;
            }
        }
        let [Some(left), Some(right)] = [0, 1].map(|side| find(&schemas[side], &self.tables[side])) else {
            return;
        };
        let position = |columns: &[ColumnInfo], name: &str| {
            let exact = columns.iter().position(|c| c.name == name);
            exact.or_else(|| columns.iter().position(|c| c.name.eq_ignore_ascii_case(name)))
        };
        let has_key = left.columns.iter().any(|c| c.primary_key);
        for (at, info) in left.columns.iter().enumerate() {
            if let Some(other) = position(&right.columns, &info.name) {
                self.common.push(Common {
                    at: [at, other],
                    key: if has_key {
                        info.primary_key
                    } else {
                        right.columns[other].primary_key
                    },
                });
            }
        }
    }

    fn reset(&mut self) {
        self.progress = Progress::Idle;
        self.script = Script::None;
    }

    fn choose(&mut self, side: usize, table: TableRef, schemas: &[Arc<Schema>; 2]) {
        let other = &mut self.tables[1 - side];
        let namesake = schemas[1 - side]
            .tables
            .iter()
            .find(|entity| entity.table.name.eq_ignore_ascii_case(&table.name));
        if other.is_none() || side == 0 {
            if let Some(entity) = namesake {
                *other = Some(entity.table.clone());
            }
        }
        self.tables[side] = Some(table);
        self.match_columns(schemas);
    }

    /// With `changes`, writes the script for them instead of the report.
    fn start(
        &mut self,
        schemas: &[Arc<Schema>; 2],
        sources: [(EngineHandle, DriverKind); 2],
        changes: Option<Changes>,
    ) -> Task<Action> {
        let mut sides = Vec::new();
        for (side, (engine, kind)) in sources.into_iter().enumerate() {
            let Some(entity) = find(&schemas[side], &self.tables[side]) else {
                return Task::none();
            };
            sides.push(Side {
                engine,
                kind,
                table: entity.table.clone(),
                columns: self
                    .common
                    .iter()
                    .map(|common| entity.columns[common.at[side]].clone())
                    .collect(),
            });
        }
        let Ok(sides) = <[Side; 2]>::try_from(sides) else {
            return Task::none();
        };
        let key: Vec<_> = (0..self.common.len()).filter(|&at| self.common[at].key).collect();
        let read = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&read);
        self.run += 1;
        let run = self.run;
        if let Some(changes) = changes {
            let (task, handle) = Task::perform(
                async move {
                    let script = sync::script(&sides, &key, changes, &counter).await;
                    script.map_err(|error| error.to_string())
                },
                move |result| Action::Compare(Command::Data(Event::Written(run, result))),
            )
            .abortable();
            self.script = Script::Writing(read, handle.abort_on_drop());
            return task;
        }
        let (task, handle) = Task::perform(
            async move {
                let report = diff::compare(&sides, &key, &counter).await;
                report.map(Arc::new).map_err(|error| error.to_string())
            },
            move |result| Action::Compare(Command::Data(Event::Done(run, result))),
        )
        .abortable();
        self.reset();
        self.progress = Progress::Running(read, handle.abort_on_drop());
        task
    }
}

impl Comparison {
    pub(super) fn data_action(
        &mut self,
        event: Event,
        sources: Option<[(EngineHandle, DriverKind); 2]>,
    ) -> Task<Action> {
        match event {
            Event::Table(side, Choice(table)) if side < 2 => {
                if let Some(schemas) = &self.schemas {
                    self.data.choose(side, table, schemas);
                }
            }
            Event::Key(at, key) => {
                if let Some(common) = self.data.common.get_mut(at) {
                    common.key = key;
                    self.data.reset();
                }
            }
            Event::Run => {
                self.limit = PAGE;
                self.filter = None;
                match (&self.schemas, sources) {
                    (Some(schemas), Some(sources)) => return self.data.start(schemas, sources, None),
                    _ => {
                        self.data.progress =
                            Progress::Failed("A connection was closed. Reconnect and try again.".into());
                    }
                }
            }
            Event::Script if !self.data.running() => {
                let all = self.filter.is_none();
                let changes = Changes {
                    insert: all || self.filter == Some(Kind::Removed),
                    update: all || self.filter == Some(Kind::Changed),
                    delete: all || self.filter == Some(Kind::Added),
                };
                match (&self.schemas, sources) {
                    (Some(schemas), Some(sources)) => {
                        return self.data.start(schemas, sources, Some(changes));
                    }
                    _ => {
                        let error = "A connection was closed. Reconnect and try again.";
                        self.data.script = Script::Failed(error.into());
                    }
                }
            }
            Event::Written(run, Err(error)) if run == self.data.run && self.data.writing() => {
                self.data.script = Script::Failed(error);
            }
            // The report stays.
            Event::Stop if self.data.writing() => self.data.script = Script::None,
            Event::Stop => self.data.progress = Progress::Idle,
            Event::Done(run, result)
                if run == self.data.run && matches!(self.data.progress, Progress::Running(..)) =>
            {
                self.data.progress = match result {
                    Ok(report) => Progress::Ready(report),
                    Err(error) => Progress::Failed(error),
                };
            }
            _ => {}
        }
        Task::none()
    }

    pub(super) fn data_view(&self) -> Element<'_, Action> {
        let Some(schemas) = &self.schemas else {
            return match &self.state {
                State::Failed(reason) => info(reason, ui::RED),
                _ => info("Reading both schemas…", ui::SOFT),
            };
        };
        let data = &self.data;
        let picker = |side: usize| {
            let choices: Vec<_> = schemas[side]
                .tables
                .iter()
                .map(|entity| Choice(entity.table.clone()))
                .collect();
            pick_list(choices, data.tables[side].clone().map(Choice), move |choice| {
                cmd(Command::Data(Event::Table(side, choice)))
            })
            .placeholder("Choose a table")
            .width(Fill)
            .text_size(14)
            .padding(10)
        };
        let ready = data.common.iter().any(|common| common.key);
        let action = if data.running() {
            control(Icon::Stop, "Stop", Command::Data(Event::Stop))
        } else {
            control(Icon::Play, "Compare rows", Command::Data(Event::Run))
                .on_press_maybe(ready.then_some(cmd(Command::Data(Event::Run))))
        };
        let mut top = column![row![picker(0), picker(1), action].spacing(12).align_y(Center)].spacing(12);
        let entities = [0, 1].map(|side| find(&schemas[side], &data.tables[side]));
        if let [Some(left), Some(right)] = entities {
            let mut keys = Row::new()
                .spacing(6)
                .align_y(Center)
                .push(ui::heading("MATCH ROWS BY"));
            for (index, common) in data.common.iter().enumerate() {
                keys = keys.push(
                    button(text(&left.columns[common.at[0]].name).size(13))
                        .style(if common.key { ui::selected } else { ui::quiet })
                        .padding([5, 9])
                        .on_press(cmd(Command::Data(Event::Key(index, !common.key)))),
                );
            }
            top = top.push(keys.wrap());
            let lonely = |side: usize, entity: &Entity| {
                let paired = |at: usize| data.common.iter().any(|common| common.at[side] == at);
                let names: Vec<_> = (0..entity.columns.len())
                    .filter(|&at| !paired(at))
                    .map(|at| entity.columns[at].name.clone())
                    .collect();
                names
            };
            let lonely = [lonely(0, left), lonely(1, right)].concat();
            if !lonely.is_empty() {
                let note = format!("Not compared, only on one side: {}", lonely.join(", "));
                top = top.push(text(note).size(13).color(ui::ORANGE));
            }
        }
        let body = match &data.progress {
            Progress::Idle if entities.iter().any(Option::is_none) => {
                info("Choose the table to compare on each side.", ui::SOFT)
            }
            Progress::Idle if !ready => info("Choose the columns that identify a row.", ui::SOFT),
            Progress::Idle => info("Both tables are read in full. Nothing is changed.", ui::SOFT),
            Progress::Running(read, _) => container(
                text(format!("Comparing… {} rows read", read.load(Ordering::Relaxed)))
                    .size(15)
                    .color(ui::SOFT),
            )
            .center(Fill)
            .into(),
            Progress::Failed(reason) => info(reason, ui::RED),
            Progress::Ready(report) => match entities[0] {
                Some(left) => self.rows(report, &left.columns),
                None => info("", ui::SOFT),
            },
        };
        column![container(top).padding([14, 24]).width(Fill), divider(), body]
            .height(Fill)
            .into()
    }

    fn rows<'a>(&'a self, report: &'a Report, columns: &'a [ColumnInfo]) -> Element<'a, Action> {
        let mut filters = Row::new().spacing(6).align_y(Center);
        let [removed, added] = report.only;
        for (kind, count) in [
            (None, removed + added + report.changed),
            (Some(Kind::Added), added),
            (Some(Kind::Removed), removed),
            (Some(Kind::Changed), report.changed),
        ] {
            let title = format!("{}  {count}", kind.map(label).unwrap_or("All"));
            filters = filters.push(
                button(text(title).size(13).color(kind.map(color).unwrap_or(ui::TEXT)))
                    .style(if self.filter == kind {
                        ui::selected
                    } else {
                        ui::quiet
                    })
                    .padding([7, 10])
                    .on_press(cmd(Command::Filter(kind))),
            );
        }
        filters = filters.push(
            text(format!("{} equal rows", report.equal))
                .size(13)
                .color(ui::SOFT),
        );
        filters = filters.push(iced::widget::space::horizontal());
        let count = match self.filter {
            None => removed + added + report.changed,
            Some(Kind::Added) => added,
            Some(Kind::Removed) => removed,
            Some(Kind::Changed) => report.changed,
        };
        let mut note = None;
        match &self.data.script {
            Script::Writing(read, _) => {
                let done = format!("Writing the script… {} rows read", read.load(Ordering::Relaxed));
                filters = filters.push(text(done).size(13).color(ui::SOFT));
            }
            script => {
                if let Script::Failed(error) = script {
                    note = Some(text(error).size(13).color(ui::RED));
                }
                let title = match self.filter {
                    None => "SQL to match baseline",
                    Some(Kind::Added) => "SQL to remove added rows",
                    Some(Kind::Removed) => "SQL to add missing rows",
                    Some(Kind::Changed) => "SQL to undo changes",
                };
                filters = filters.push(
                    button(text(title).size(13))
                        .style(ui::secondary)
                        .padding([7, 12])
                        .on_press_maybe((count > 0).then_some(cmd(Command::Data(Event::Script)))),
                );
            }
        }
        let headings = row![
            ui::heading("CHANGE").width(104),
            ui::heading("ROW").width(Length::FillPortion(3)),
            ui::heading("BASELINE").width(Length::FillPortion(4)),
            ui::heading("TARGET").width(Length::FillPortion(4)),
        ]
        .spacing(14);
        let mut list = Column::new().width(Fill);
        let mut matches = report
            .differences
            .iter()
            .filter(|d| self.filter.is_none_or(|kind| kind_of(d) == kind))
            .peekable();
        if matches.peek().is_none() {
            let note = if report.changed + added + removed == 0 {
                "Both tables have the same rows."
            } else {
                "No rows match this filter."
            };
            list = list.push(container(text(note).size(14).color(ui::ACCENT)).padding(24));
        }
        for difference in matches.by_ref().take(self.limit) {
            list = list.push(self.line(difference, columns)).push(divider());
        }
        if matches.next().is_some() {
            list = list.push(
                container(
                    button(text("Show more").size(13))
                        .style(ui::secondary)
                        .padding([7, 10])
                        .on_press(cmd(Command::More)),
                )
                .padding(12),
            );
        } else if [added, removed, report.changed]
            .iter()
            .any(|&count| count > SHOWN as u64)
        {
            let note =
                format!("Only the first {SHOWN} rows of each kind are listed. The counts include all.");
            list = list.push(container(text(note).size(13).color(ui::MUTED)).padding(24));
        }
        column![
            container(column![filters].push(note).spacing(10))
                .padding([14, 24])
                .width(Fill),
            container(headings)
                .width(Fill)
                .padding([12, 24])
                .style(ui::surface(ui::RAISED)),
            scrollable(list).height(Fill)
        ]
        .height(Fill)
        .into()
    }

    fn line<'a>(&'a self, difference: &'a Difference, columns: &'a [ColumnInfo]) -> Element<'a, Action> {
        let kind = kind_of(difference);
        let tint = color(kind);
        let tag = container(text(label(kind)).font(ui::BOLD).size(12).color(tint))
            .style(ui::frame(tint.scale_alpha(0.10), tint.scale_alpha(0.25)))
            .padding([4, 9]);
        let name = |at: usize| columns[self.data.common[at].at[0]].name.as_str();
        // For a changed row, only what changed. Otherwise, everything but its key.
        let listed = |at: usize| match kind {
            Kind::Changed => difference.changed.contains(&at),
            _ => !self.data.common[at].key,
        };
        let values = |row: &DataRow, included: &dyn Fn(usize) -> bool| {
            let parts: Vec<_> = (0..row.len())
                .filter(|&at| included(at))
                .map(|at| format!("{} = {}", name(at), show(&row[at])))
                .collect();
            parts.join("\n")
        };
        let key = difference.before.as_ref().or(difference.after.as_ref());
        let key = key.map(|row| values(row, &|at| self.data.common[at].key));
        let cell = |row: &Option<DataRow>, tone| {
            let shown = row.as_ref().map(|row| values(row, &listed));
            text(shown.unwrap_or_else(|| "—".into()))
                .size(13)
                .color(if row.is_some() { tone } else { ui::MUTED })
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Length::FillPortion(4))
        };
        let line = row![
            container(tag).width(104),
            text(key.unwrap_or_default())
                .font(ui::BOLD)
                .size(13)
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Length::FillPortion(3)),
            cell(&difference.before, ui::SOFT),
            cell(&difference.after, ui::TEXT),
        ]
        .spacing(14);
        container(line).padding([9, 24]).width(Fill).into()
    }
}

fn kind_of(difference: &Difference) -> Kind {
    match (&difference.before, &difference.after) {
        (None, _) => Kind::Added,
        (_, None) => Kind::Removed,
        _ => Kind::Changed,
    }
}

fn show(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        // Quotes tell empty text and the text NULL apart from a missing value.
        Value::Text(text) if text.trim() != text || text.is_empty() || text == "NULL" => format!("'{text}'"),
        value => value.preview(120).into_owned(),
    }
}
