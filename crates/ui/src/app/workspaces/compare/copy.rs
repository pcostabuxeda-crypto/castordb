//! Copying tables from the first connection to the second.
use super::super::{Action, Desktop, Id, Request, Task};
use super::view::{cmd, divider, info};
use super::{Command, Comparison, State};
use crate::design::{self as ui, Icon};
use castordb_core::engine::QueryId;
use castordb_core::schema::Schema;
use castordb_core::transfer::{self, Outcome, Plan, Status};
use castordb_core::DriverKind;
use iced::widget::{button, checkbox, column, container, pick_list, row, scrollable, text, Column};
use iced::{Center, Element, Fill};
use std::fmt;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum Event {
    Into(Place),
    Mark(usize, bool),
    /// All the tables that the target does not have yet, or none.
    MarkAll(bool),
    Run,
    Stop,
}

/// A schema of the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place(Option<String>);

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.as_deref().unwrap_or("Default schema"))
    }
}

struct Table {
    name: String,
    columns: usize,
    /// The target has it, so it only gets the rows.
    there: bool,
    marked: bool,
}

#[derive(Default)]
pub(super) struct Copy {
    schemas: Vec<Place>,
    into: Option<Place>,
    tables: Vec<Table>,
    plan: Arc<Plan>,
    /// Why there is no plan.
    problem: Option<String>,
    /// The last copy, how it goes and how many tables it has.
    run: Option<(QueryId, Status, usize)>,
}

fn msg(event: Event) -> Action {
    cmd(Command::Copy(event))
}

impl Copy {
    pub(super) fn running(&self) -> Option<QueryId> {
        match self.run {
            Some((id, Status::Running(_), _)) => Some(id),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn finished(&self) -> bool {
        matches!(self.run, Some((_, Status::Done(_), 1)))
    }

    /// Keeps the result of the last copy when the schemas are read again.
    pub(super) fn carry(self) -> Self {
        Self {
            into: self.into,
            run: self.run,
            ..Self::default()
        }
    }

    /// Call when the schemas arrive. `user` is who connects to the target.
    pub(super) fn load(&mut self, schemas: &[Arc<Schema>; 2], kinds: [DriverKind; 2], user: &str) {
        self.schemas = transfer::schemas(kinds[1], &schemas[1])
            .into_iter()
            .map(Place)
            .collect();
        if !self.into.as_ref().is_some_and(|into| self.schemas.contains(into)) {
            // In Oracle every user has a schema of the same name.
            let own = Place(Some(user.to_uppercase()));
            let own = (kinds[1] == DriverKind::Oracle && self.schemas.contains(&own)).then_some(own);
            self.into = own.or_else(|| self.schemas.first().cloned());
        }
        self.list(schemas);
        self.prepare(schemas, kinds);
    }

    fn list(&mut self, schemas: &[Arc<Schema>; 2]) {
        let into = self.into.as_ref().and_then(|into| into.0.as_deref());
        let tables = schemas[0].tables.iter().map(|entity| Table {
            name: entity.table.display_name(),
            columns: entity.columns.len(),
            there: transfer::existing(&entity.table, &schemas[1], into).is_some(),
            marked: false,
        });
        self.tables = tables.collect();
    }

    fn marked(&self) -> Vec<usize> {
        (0..self.tables.len())
            .filter(|&at| self.tables[at].marked)
            .collect()
    }

    fn prepare(&mut self, schemas: &[Arc<Schema>; 2], kinds: [DriverKind; 2]) {
        let into = self.into.as_ref().and_then(|into| into.0.as_deref());
        let plan = transfer::plan(
            (&schemas[0], kinds[0]),
            (&schemas[1], kinds[1]),
            into,
            &self.marked(),
        );
        self.problem = plan.as_ref().err().cloned();
        self.plan = Arc::new(plan.unwrap_or_default());
    }
}

impl Desktop {
    pub(super) fn copy_action(&mut self, event: Event) -> Task<Action> {
        let request = self.active_app().next_query_id;
        let engine = |id: Id| {
            let found = self.workspaces.iter().find(|w| w.id == id);
            found.and_then(|w| w.app.engine.clone())
        };
        let Some(c) = &mut self.comparison else {
            return Task::none();
        };
        let kinds = c.pair.each_ref().map(|source| source.kind);
        let copy = &mut c.copy;
        if let (Some(id), Event::Stop) = (copy.running(), &event) {
            if let Some(target) = engine(c.pair[1].id) {
                let _ = target.send(Request::Cancel { id });
            }
        }
        let Some(schemas) = c.schemas.as_ref().filter(|_| copy.running().is_none()) else {
            return Task::none();
        };
        match event {
            Event::Into(into) => {
                copy.into = Some(into);
                copy.list(schemas);
            }
            Event::Mark(at, marked) => {
                if let Some(table) = copy.tables.get_mut(at) {
                    table.marked = marked;
                }
            }
            Event::MarkAll(marked) => {
                for table in &mut copy.tables {
                    table.marked = marked && !table.there;
                }
            }
            Event::Run => {
                let plan = &copy.plan;
                if plan.tables() == 0 || c.pair[1].read_only {
                    return Task::none();
                }
                let sent = engine(c.pair[0].id)
                    .zip(engine(c.pair[1].id))
                    .is_some_and(|(source, target)| {
                        let plan = Arc::clone(plan);
                        let copy = Request::Copy {
                            id: request,
                            source,
                            plan,
                        };
                        target.send(copy).is_ok()
                    });
                let status = if sent {
                    Status::Running(transfer::Progress::default())
                } else {
                    Status::Done(Arc::new(Outcome {
                        failed: vec!["A connection was closed. Reconnect and try again.".into()],
                        ..Outcome::default()
                    }))
                };
                copy.run = Some((request, status, plan.tables()));
                self.active_app().next_query_id += 1;
                return Task::none();
            }
            Event::Stop => return Task::none(),
        }
        copy.run = None;
        copy.prepare(schemas, kinds);
        Task::none()
    }

    /// How a copy goes, from the engine of the target.
    pub(in super::super) fn copy_status(&mut self, id: QueryId, status: Status) -> Task<Action> {
        let Some(c) = &mut self.comparison else {
            return Task::none();
        };
        let Some((_, current, _)) = c.copy.run.as_mut().filter(|(run, ..)| *run == id) else {
            return Task::none();
        };
        let done = matches!(status, Status::Done(_));
        *current = status;
        if !done {
            return Task::none();
        }
        let target = c.pair[1].id;
        let target = self.workspaces.iter().find(|w| w.id == target);
        if let Some(engine) = target.and_then(|w| w.app.engine.as_ref()) {
            let _ = engine.send(Request::RefreshTables);
        }
        // The new tables are there now.
        self.compare(Command::Refresh)
    }
}

impl Comparison {
    pub(super) fn copy_view(&self) -> Element<'_, Action> {
        let copy = &self.copy;
        let running = copy.running().is_some();
        let mut top = Column::new().spacing(12);
        let marked = copy.tables.iter().filter(|table| table.marked).count();
        let ready = copy.problem.is_none() && marked > 0 && !self.pair[1].read_only && !running;
        let action = if running {
            button(text("Stop").size(13))
                .padding([9, 16])
                .style(ui::secondary)
                .on_press(msg(Event::Stop))
        } else {
            button(text("Copy").size(13).font(ui::BOLD))
                .padding([9, 16])
                .style(ui::primary)
                .on_press_maybe(ready.then_some(msg(Event::Run)))
        };
        let state = match (&copy.run, &copy.problem) {
            (Some((_, status, tables)), _) => {
                let color = match status {
                    Status::Running(_) => ui::SOFT,
                    Status::Done(outcome) if outcome.failed.is_empty() && !outcome.cancelled => ui::ACCENT,
                    Status::Done(_) => ui::RED,
                };
                text(summary(status, *tables)).color(color)
            }
            _ if self.pair[1].read_only => text("The connection to copy to is read only.").color(ui::ORANGE),
            (None, Some(error)) => text(error).color(ui::RED),
            (None, None) => text("Choose the tables to copy.").color(ui::SOFT),
        };
        let mut line = row![state.size(13).width(Fill).wrapping(text::Wrapping::WordOrGlyph)]
            .align_y(Center)
            .spacing(10);
        if copy.schemas.len() > 1 && !running {
            line = line.push(text("Into schema").size(13).color(ui::SOFT)).push(
                pick_list(&copy.schemas[..], copy.into.clone(), |into| {
                    msg(Event::Into(into))
                })
                .text_size(13)
                .padding(8),
            );
        }
        top = top.push(line.push(action));
        let notes: Vec<(&String, ui::Tone)> = match &copy.run {
            Some((_, Status::Done(outcome), _)) => {
                let failed = outcome.failed.iter().map(|text| (text, ui::RED));
                failed
                    .chain(outcome.notes.iter().map(|text| (text, ui::ORANGE)))
                    .collect()
            }
            None => copy.plan.notes.iter().map(|text| (text, ui::ORANGE)).collect(),
            _ => Vec::new(),
        };
        if !notes.is_empty() {
            let mut list = Column::new().spacing(5).width(Fill);
            for (note, color) in notes {
                list = list.push(
                    text(note)
                        .size(13)
                        .color(color)
                        .wrapping(text::Wrapping::WordOrGlyph),
                );
            }
            top = top.push(container(scrollable(list)).max_height(150));
        }
        let mut body = column![container(top).padding([14, 24]).width(Fill), divider()];
        if copy.tables.is_empty() {
            let message = match &self.state {
                State::Failed(reason) => info(reason, ui::RED),
                _ if self.schemas.is_none() => info("Reading both schemas…", ui::SOFT),
                _ => info("The first connection has no tables.", ui::SOFT),
            };
            return body.push(message).height(Fill).into();
        }
        let new = copy.tables.iter().filter(|table| !table.there).count();
        let all = new > 0 && copy.tables.iter().all(|table| table.marked || table.there);
        let all = checkbox(all)
            .label(format!("{marked} of {} selected", copy.tables.len()))
            .size(15)
            .text_size(13)
            .on_toggle_maybe((!running && new > 0).then_some(|all| msg(Event::MarkAll(all))));
        body = body.push(container(all).padding([12, 24]));
        let mut list = Column::new().spacing(10).width(Fill);
        for (at, table) in copy.tables.iter().enumerate() {
            let mark = move |marked| msg(Event::Mark(at, marked));
            let (note, color) = if table.there {
                ("Already there: its rows are added".to_owned(), ui::ORANGE)
            } else {
                (format!("New table, {} columns", table.columns), ui::MUTED)
            };
            list = list.push(
                row![
                    checkbox(table.marked)
                        .size(15)
                        .on_toggle_maybe((!running).then_some(mark)),
                    Icon::Table.draw(15.0, ui::BLUE),
                    text(&table.name).size(13).width(Fill),
                    text(note).size(13).color(color).width(Fill),
                ]
                .spacing(8)
                .align_y(Center),
            );
        }
        let list = scrollable(container(list).padding([4, 24]))
            .width(Fill)
            .height(Fill);
        body.push(list).height(Fill).into()
    }
}

fn summary(status: &Status, tables: usize) -> String {
    let count = |tables: usize| match tables {
        1 => "1 table".to_owned(),
        tables => format!("{tables} tables"),
    };
    let rows = |rows: u64| crate::profiling::count(rows as usize);
    match status {
        Status::Running(progress) if progress.table.is_empty() => "Starting the copy…".into(),
        Status::Running(progress) => format!(
            "Copying {}, {} of {tables}. {} rows copied…",
            progress.table,
            progress.tables + 1,
            rows(progress.rows)
        ),
        Status::Done(outcome) => {
            let done = format!(
                "{} and {} rows copied.",
                count(outcome.tables),
                rows(outcome.rows)
            );
            if outcome.cancelled {
                format!("Stopped. {done}")
            } else if !outcome.failed.is_empty() {
                format!("{done} {} failed.", count(outcome.failed.len()))
            } else {
                done
            }
        }
    }
}
