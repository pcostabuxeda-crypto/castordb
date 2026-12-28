//! Full-window view of one table's keys, indexes, triggers and SQL.
use crate::app::Message;
use crate::design::{self as ui, Icon};
use crate::highlighter::{self, SqlHighlighter};
use crate::{designer, test_data};
use castordb_core::structure::{Item, Structure};
use castordb_core::TableRef;
use iced::widget::{column, container, row, scrollable, space, text, text_editor, Column};
use iced::{Center, Element, Fill, Font, Task};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum Action {
    Open(TableRef),
    Close,
    Editor(text_editor::Action),
    Copy,
}

fn msg(action: Action) -> Message {
    Message::Structure(action)
}

pub struct View {
    pub id: u64,
    table: TableRef,
    /// Views have no form.
    is_table: bool,
    result: Option<Result<Arc<Structure>, String>>,
    /// Holds the SQL so that part of it can be selected and copied.
    sql: text_editor::Content,
    copied: bool,
    /// Go to the form that changes the table as soon as this arrives.
    pub modify: bool,
}

impl View {
    pub fn loading(id: u64, table: TableRef, is_table: bool) -> Self {
        Self {
            id,
            table,
            is_table,
            result: None,
            sql: text_editor::Content::new(),
            copied: false,
            modify: false,
        }
    }

    pub fn loaded(&mut self, result: Result<Arc<Structure>, String>) {
        if let Ok(structure) = &result {
            self.sql = text_editor::Content::with_text(&structure.sql);
        }
        self.result = Some(result);
    }

    /// Opens the form, if that is what it was loaded for.
    pub fn form(&self) -> Option<designer::Action> {
        match &self.result {
            Some(Ok(structure)) if self.modify && self.is_table => Some(designer::Action::Modify(
                self.table.clone(),
                Arc::clone(structure),
            )),
            _ => None,
        }
    }

    pub fn update(&mut self, action: Action) -> Task<Message> {
        match action {
            Action::Editor(action) if !action.is_edit() => self.sql.perform(action),
            Action::Copy => {
                if let Some(Ok(structure)) = &self.result {
                    self.copied = true;
                    return iced::clipboard::write(structure.sql.clone());
                }
            }
            _ => {}
        }
        Task::none()
    }

    pub fn view(&self, can_write: bool) -> Element<'_, Message> {
        let mut bar = row![
            Icon::Columns.draw(20.0, ui::ACCENT),
            text("Structure").font(ui::BOLD).size(17),
            text(self.table.display_name()).size(15).color(ui::SOFT),
            space().width(Fill)
        ]
        .align_y(Center)
        .spacing(10);
        let body: Element<'_, Message> = match &self.result {
            None => note("Loading keys, indexes and triggers…"),
            Some(Err(error)) => note(error),
            Some(Ok(structure)) => {
                if self.is_table && can_write {
                    let modify = designer::Action::Modify(self.table.clone(), Arc::clone(structure));
                    let fill = test_data::Action::Open(self.table.clone(), Arc::clone(structure));
                    bar = bar
                        .push(
                            ui::action(Icon::Plus, "Test data", Message::TestData(fill)).style(ui::secondary),
                        )
                        .push(
                            ui::action(Icon::Edit, "Modify", Message::Designer(modify)).style(ui::secondary),
                        );
                }
                bar = bar.push(
                    ui::action(
                        Icon::Copy,
                        if self.copied { "Copied" } else { "Copy SQL" },
                        msg(Action::Copy),
                    )
                    .style(ui::secondary),
                );
                let lists = column![
                    section("KEYS", "No keys", &structure.keys),
                    section("INDEXES", "No other indexes", &structure.indexes),
                    section("TRIGGERS", "No triggers", &structure.triggers),
                ]
                .spacing(24);
                let panel = container(scrollable(container(lists).padding(16)))
                    .width(360)
                    .height(Fill)
                    .style(ui::surface(ui::PANEL));
                let mut source = column![ui::whole_rows(16, 14.0 * 1.3, |padding| text_editor(&self.sql)
                    .height(Fill)
                    .padding(padding)
                    .size(14)
                    .font(Font::MONOSPACE)
                    .on_action(|action| msg(Action::Editor(action)))
                    .highlight_with::<SqlHighlighter>(Default::default(), highlighter::format)
                    .into())];
                if structure.rebuilt {
                    source = source.push(
                        container(
                            text(
                                "Written by CastorDB from the database catalog. Comments, permissions and \
                                 some engine options are not included.",
                            )
                            .size(12)
                            .color(ui::MUTED),
                        )
                        .padding([9, 16]),
                    );
                }
                row![panel, source.width(Fill)].height(Fill).into()
            }
        };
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

fn note(label: &str) -> Element<'_, Message> {
    container(text(label).color(ui::SOFT)).center(Fill).into()
}

fn section<'a>(title: &'static str, empty: &'static str, items: &'a [Item]) -> Element<'a, Message> {
    let mut list = Column::new().spacing(12).push(ui::heading(title));
    if items.is_empty() {
        list = list.push(text(empty).size(13).color(ui::MUTED));
    }
    for item in items {
        let mut entry = Column::new().spacing(3);
        // SQLite leaves most keys without a name.
        if !item.name.is_empty() {
            entry = entry.push(text(&item.name).size(13).wrapping(text::Wrapping::WordOrGlyph));
        }
        list = list.push(
            entry.push(
                text(&item.detail)
                    .size(12)
                    .color(ui::SOFT)
                    .wrapping(text::Wrapping::WordOrGlyph),
            ),
        );
    }
    list.width(Fill).into()
}
