//! Full-window choice of what goes into a backup, and its progress.
use std::path::PathBuf;

use castordb_core::backup::Status;
use castordb_core::engine::QueryId;
use castordb_core::{TableInfo, TableKind};
use iced::widget::{button, checkbox, column, container, row, scrollable, space, text, Column};
use iced::{Center, Element, Fill};

use crate::app::Message;
use crate::design::{self as ui, Icon};

#[derive(Clone, Debug)]
pub enum Action {
    Open,
    Close,
    Mark(usize, bool),
    MarkAll(bool),
    /// Choose the file.
    Save,
    Picked(Option<PathBuf>),
    Stop,
}

fn msg(action: Action) -> Message {
    Message::Backup(action)
}

#[derive(Default)]
pub struct View {
    /// A backup goes on while the user does something else.
    pub open: bool,
    tables: Vec<(TableInfo, bool)>,
    /// The last backup, how it goes and how many tables it has.
    run: Option<(QueryId, Status, usize)>,
}

impl View {
    /// Shows `tables`, all of them marked, unless a backup is running.
    pub fn show<'a>(&mut self, tables: impl Iterator<Item = &'a TableInfo>) {
        self.open = true;
        if self.running().is_none() {
            self.tables = tables.map(|table| (table.clone(), true)).collect();
            self.run = None;
        }
    }

    pub fn mark(&mut self, table: Option<usize>, marked: bool) {
        for (index, (_, mark)) in self.tables.iter_mut().enumerate() {
            if table.is_none_or(|table| table == index) {
                *mark = marked;
            }
        }
    }

    pub fn marked(&self) -> Vec<TableInfo> {
        let marked = self.tables.iter().filter(|(_, marked)| *marked);
        marked.map(|(table, _)| table.clone()).collect()
    }

    pub fn running(&self) -> Option<QueryId> {
        match self.run {
            Some((id, Status::Running(_), _)) => Some(id),
            _ => None,
        }
    }

    pub fn start(&mut self, id: QueryId) {
        let tables = self.marked().iter().filter(|info| is_table(info)).count();
        self.run = Some((id, Status::Running(Default::default()), tables));
    }

    /// Returns what to tell the user if this view is closed.
    pub fn update(&mut self, id: QueryId, status: Status) -> Option<String> {
        let (_, current, tables) = self.run.as_mut().filter(|(run, ..)| *run == id)?;
        *current = status;
        let done = !matches!(current, Status::Running(_));
        (done && !self.open).then(|| summary(current, *tables))
    }

    pub fn view(&self) -> Element<'_, Message> {
        let running = self.running().is_some();
        let marked = self.tables.iter().filter(|(_, marked)| *marked).count();
        let bar = row![
            Icon::Download.draw(20.0, ui::ACCENT),
            text("Back up").font(ui::BOLD).size(17),
            space().width(Fill),
            ui::action(Icon::Close, "Close", msg(Action::Close)),
        ]
        .align_y(Center)
        .spacing(10);
        let button = if running {
            ui::action(Icon::Stop, "Stop", msg(Action::Stop)).style(ui::secondary)
        } else {
            button(text("Save as…").size(13).font(ui::BOLD))
                .padding([9, 16])
                .style(ui::primary)
                .on_press_maybe((marked > 0).then_some(msg(Action::Save)))
        };
        let state = match &self.run {
            Some((_, status, tables)) => {
                let color = match status {
                    Status::Failed(_) => ui::RED,
                    Status::Finished { .. } => ui::ACCENT,
                    _ => ui::SOFT,
                };
                text(summary(status, *tables)).color(color)
            }
            None => text("One SQL file that creates them again, with their rows.").color(ui::SOFT),
        };
        let top = row![
            state.size(13).width(Fill).wrapping(text::Wrapping::WordOrGlyph),
            button
        ]
        .align_y(Center)
        .spacing(10);
        let all = checkbox(marked == self.tables.len())
            .label(format!("{marked} of {} selected", self.tables.len()))
            .size(15)
            .text_size(13)
            .on_toggle_maybe((!running).then_some(|all| msg(Action::MarkAll(all))));
        let mut list = Column::new().spacing(10);
        for (index, (info, marked)) in self.tables.iter().enumerate() {
            let (icon, color) = if is_table(info) {
                (Icon::Table, ui::BLUE)
            } else {
                (Icon::View, ui::ORANGE)
            };
            let mark = move |marked| msg(Action::Mark(index, marked));
            list = list.push(
                row![
                    checkbox(*marked)
                        .size(15)
                        .on_toggle_maybe((!running).then_some(mark)),
                    icon.draw(15.0, color),
                    text(info.table.display_name()).size(13),
                ]
                .spacing(8)
                .align_y(Center),
            );
        }
        column![
            container(bar)
                .padding([12, 16])
                .style(ui::surface(ui::PANEL))
                .width(Fill),
            ui::divider(),
            container(top).padding(16),
            container(all).padding([0, 16]),
            container(scrollable(list).width(Fill).height(Fill)).padding(16),
            ui::divider(),
            container(
                text(
                    "Includes tables, rows, keys, indexes, triggers and views. Users, permissions, functions \
                     and procedures are not included. Do not change the data meanwhile."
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

fn is_table(info: &TableInfo) -> bool {
    info.kind == TableKind::Table
}

fn summary(status: &Status, tables: usize) -> String {
    match status {
        Status::Running(progress) if progress.table.is_empty() => "Starting the backup…".into(),
        Status::Running(progress) => format!(
            "Reading {}. {} of {tables} tables and {} rows written…",
            progress.table, progress.tables, progress.rows
        ),
        Status::Finished { path, rows } => format!("{rows} rows saved to {}", path.display()),
        Status::Cancelled => "Backup stopped. No file was written.".into(),
        Status::Failed(error) => format!("Backup failed, and no file was written. {error}"),
    }
}
