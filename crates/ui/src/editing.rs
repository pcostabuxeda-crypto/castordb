//! Staged table edits. The paged result remains an immutable source of originals.

use std::{collections::BTreeMap, sync::Arc};

use castordb_core::edits::{Change, EditPlan, Fields};
use castordb_core::{ColumnInfo, DriverKind, Row, TableRef, Value};
use iced::widget::{button, column, container, row, scrollable, space, text, text_input, Column};
use iced::{Center, Element, Fill, Font};

use crate::app::Message;
use crate::design::{self as ui, Icon};
use crate::grid::ResultGrid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    Existing(usize),
    New(usize),
}

impl Target {
    fn label(self) -> String {
        match self {
            Self::Existing(i) => format!("Row {}", i + 1),
            Self::New(i) => format!("New row {i}"),
        }
    }

    fn original(self, rows: &[Row]) -> Option<&Row> {
        match self {
            Self::Existing(i) => rows.get(i),
            Self::New(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Action {
    Start,
    Select(Target, usize),
    Add,
    Set(Value),
    Reset,
    Delete,
    Undo(Target),
    Review,
    Commit,
    Exit,
    Discard,
    Back,
}

#[derive(Default)]
struct Draft {
    fields: Fields,
    deleted: bool,
}

enum Screen {
    Grid,
    Review(Arc<EditPlan>),
    Saving,
    Discard,
}

pub struct Editing {
    kind: DriverKind,
    table: TableRef,
    columns: Vec<ColumnInfo>,
    selected: Option<(Target, usize)>,
    pending: BTreeMap<Target, Draft>,
    next: usize,
    screen: Screen,
    error: Option<String>,
    pub refresh: bool,
}

pub enum Effect {
    Stay,
    Focus,
    Leave,
    Apply(Arc<EditPlan>),
}

impl Editing {
    pub fn new(kind: DriverKind, table: TableRef, columns: Vec<ColumnInfo>) -> Self {
        Self {
            kind,
            table,
            columns,
            selected: None,
            pending: BTreeMap::new(),
            next: 1,
            screen: Screen::Grid,
            error: None,
            refresh: false,
        }
    }

    pub fn changed(&self, row: usize, column: usize) -> Option<&Value> {
        self.pending
            .get(&Target::Existing(row))
            .filter(|d| !d.deleted)?
            .fields
            .get(&column)
    }

    pub fn deleted(&self, row: usize) -> bool {
        self.pending
            .get(&Target::Existing(row))
            .is_some_and(|d| d.deleted)
    }

    pub fn failed(&mut self, error: String) {
        self.error = Some(error);
        self.screen = Screen::Grid;
    }

    pub fn saving(&self) -> bool {
        matches!(self.screen, Screen::Saving)
    }

    pub fn dirty(&self) -> bool {
        !self.pending.is_empty()
    }

    fn writable(&self, target: Target, column: usize, rows: &[Row]) -> bool {
        let Some(info) = self.columns.get(column) else {
            return false;
        };
        if self.pending.get(&target).is_some_and(|d| d.deleted)
            || matches!(info.data_type.to_ascii_lowercase().as_str(), "blob" | "bytea")
        {
            return false;
        }
        match target {
            Target::Existing(i) => {
                !info.primary_key
                    && rows.get(i).and_then(|r| r.get(column)).is_some_and(|v| {
                        !matches!(v, Value::Bytes(_))
                            && !matches!(v, Value::Text(s) if s.contains(['\n', '\r']))
                    })
            }
            Target::New(_) => self.pending.contains_key(&target),
        }
    }

    pub fn update(&mut self, action: Action, rows: &[Row]) -> Effect {
        use Action::*;
        match (&self.screen, &action) {
            (Screen::Saving, _) => return Effect::Stay,
            (Screen::Review(plan), Commit) => {
                let plan = Arc::clone(plan);
                self.screen = Screen::Saving;
                self.refresh = true;
                return Effect::Apply(plan);
            }
            (Screen::Discard, Discard) => return Effect::Leave,
            (Screen::Review(_), Exit) => {
                self.screen = Screen::Discard;
                return Effect::Stay;
            }
            (_, Back) => {
                self.screen = Screen::Grid;
                return Effect::Stay;
            }
            (Screen::Grid, _) => {}
            _ => return Effect::Stay,
        }
        self.error = None;
        match action {
            Select(target, index) => {
                if index >= self.columns.len()
                    || (target.original(rows).is_none() && !self.pending.contains_key(&target))
                {
                    return Effect::Stay;
                }
                self.selected = Some((target, index));
                if self.writable(target, index, rows) {
                    return Effect::Focus;
                }
            }
            Add => {
                let target = Target::New(self.next);
                self.next += 1;
                self.pending.insert(target, Draft::default());
                let index = self.columns.iter().position(|c| !c.primary_key).unwrap_or(0);
                self.selected = Some((target, index));
                return Effect::Focus;
            }
            Set(_) | Reset => {
                let Some((target, index)) = self.selected else {
                    return Effect::Stay;
                };
                if !self.writable(target, index, rows) {
                    return Effect::Stay;
                }
                let original = target.original(rows).and_then(|r| r.get(index));
                let draft = self.pending.entry(target).or_default();
                if let Set(value) = action {
                    let unchanged = original.is_some_and(|old| {
                        old.is_null() == value.is_null() && old.to_text() == value.to_text()
                    });
                    if unchanged {
                        draft.fields.remove(&index);
                    } else {
                        draft.fields.insert(index, value);
                    }
                } else {
                    draft.fields.remove(&index);
                }
                if draft.fields.is_empty() && original.is_some() {
                    self.pending.remove(&target);
                }
            }
            Delete => {
                if let Some((target @ Target::Existing(_), _)) = self.selected {
                    self.pending.entry(target).or_default().deleted = true;
                }
            }
            Undo(target) => {
                if self
                    .pending
                    .get(&target)
                    .is_some_and(|d| d.deleted && !d.fields.is_empty())
                {
                    if let Some(draft) = self.pending.get_mut(&target) {
                        draft.deleted = false;
                    }
                } else {
                    self.pending.remove(&target);
                    if matches!(target, Target::New(_)) && self.selected.is_some_and(|(t, _)| t == target) {
                        self.selected = None;
                    }
                }
            }
            Review => {
                let changes = self.pending.iter().map(|(target, draft)| match target {
                    Target::New(_) => Change::Insert(&draft.fields),
                    Target::Existing(i) if draft.deleted => Change::Delete(&rows[*i]),
                    Target::Existing(i) => Change::Update(&rows[*i], &draft.fields),
                });
                match EditPlan::new(self.kind, &self.table, &self.columns, changes) {
                    Ok(plan) => self.screen = Screen::Review(Arc::new(plan)),
                    Err(error) => self.error = Some(error.to_string()),
                }
            }
            Exit if self.pending.is_empty() => return Effect::Leave,
            Exit => self.screen = Screen::Discard,
            _ => {}
        }
        Effect::Stay
    }
}

fn control(label: &str, action: Action) -> iced::widget::Button<'_, Message> {
    button(text(label).size(13))
        .padding([7, 11])
        .style(ui::secondary)
        .on_press(Message::Edit(action))
}

impl Editing {
    pub fn view<'a>(&'a self, grid: &'a ResultGrid) -> Element<'a, Message> {
        let count = self.pending.len();
        let title = row![
            Icon::Table.draw(18.0, ui::ACCENT),
            text(self.table.display_name()).font(ui::BOLD).size(17),
            text(self.kind.to_string()).size(12).color(ui::MUTED),
            space().width(Fill),
            text(format!("{count} pending")).size(13).color(ui::ORANGE),
        ]
        .spacing(12)
        .align_y(Center);
        let (bar, body): (_, Element<'a, Message>) = match &self.screen {
            Screen::Saving => (title, container(text("Applying changes…")).center(Fill).into()),
            Screen::Discard => (
                title,
                container(
                    column![
                        text("Discard all pending changes?").size(21).font(ui::BOLD),
                        text("These edits have not been saved to the database.")
                            .size(14)
                            .color(ui::SOFT),
                        row![
                            control("Keep editing", Action::Back),
                            control("Discard changes", Action::Discard).style(ui::danger)
                        ]
                        .spacing(10)
                    ]
                    .spacing(18),
                )
                .center(Fill)
                .into(),
            ),
            Screen::Review(plan) => {
                let bar = title
                    .push(control("Back to editing", Action::Back))
                    .push(control("Commit changes", Action::Commit).style(ui::primary));
                let mut sql = column![
                    ui::heading("SQL PREVIEW"),
                    text(
                        "One transaction. If a row has changed or a statement fails, all changes roll back."
                    )
                    .size(14)
                    .color(ui::SOFT),
                    text("BEGIN;").font(Font::MONOSPACE).size(14).color(ui::BLUE)
                ]
                .spacing(14)
                .padding(24)
                .width(Fill);
                for statement in plan.statements() {
                    let color = if statement.starts_with("DELETE") {
                        ui::RED
                    } else {
                        ui::TEXT
                    };
                    sql = sql.push(
                        container(
                            text(format!("{statement};"))
                                .size(14)
                                .font(Font::MONOSPACE)
                                .color(color),
                        )
                        .padding(14)
                        .width(Fill)
                        .style(ui::frame(ui::PANEL, ui::LINE)),
                    );
                }
                (
                    bar,
                    scrollable(sql.push(text("COMMIT;").font(Font::MONOSPACE).size(14).color(ui::BLUE)))
                        .height(Fill)
                        .into(),
                )
            }
            Screen::Grid => {
                let bar = title
                    .push(ui::action(Icon::Plus, "Add row", Message::Edit(Action::Add)).style(ui::secondary))
                    .push(
                        button(text("Review SQL").size(13))
                            .padding([7, 11])
                            .style(ui::primary)
                            .on_press_maybe((count > 0).then_some(Message::Edit(Action::Review))),
                    )
                    .push(control("Exit", Action::Exit));
                let mut hint = row![
                    text("Double-click a cell to edit").color(ui::SOFT).size(13),
                    space().width(Fill),
                    text("Modified").size(12).color(ui::ORANGE),
                    text("Deleted").size(12).color(ui::RED)
                ]
                .align_y(Center)
                .spacing(14);
                if grid.has_more() && !grid.is_loading() && !self.refresh {
                    hint = hint.push(ui::action(Icon::More, "Load more", Message::LoadMore));
                }
                let left = column![
                    container(hint).padding([10, 14]).width(Fill),
                    ui::divider(),
                    grid.edit_view(self)
                ]
                .width(Fill)
                .height(Fill);
                let mut panel = column![ui::heading("ROW EDITOR")]
                    .spacing(12)
                    .padding(16)
                    .width(Fill);
                if let Some(error) = &self.error {
                    panel = panel.push(text(error).size(13).color(ui::RED));
                }
                if let Some((target, index)) = self.selected {
                    panel = panel.push(self.form(target, index, grid.rows()));
                } else {
                    panel = panel.push(
                        text("Double-click a cell or add a new row. Changes stay here until you commit.")
                            .size(14)
                            .color(ui::SOFT),
                    );
                }
                panel = panel.push(ui::divider()).push(ui::heading("PENDING CHANGES"));
                if count == 0 {
                    panel = panel.push(text("No changes yet").size(13).color(ui::MUTED));
                }
                for (&target, draft) in &self.pending {
                    let (verb, color) = match target {
                        Target::New(_) => ("Insert", ui::ACCENT),
                        _ if draft.deleted => ("Delete", ui::RED),
                        _ => ("Update", ui::ORANGE),
                    };
                    let index = draft.fields.keys().next().copied().unwrap_or(0);
                    panel = panel.push(
                        row![
                            button(
                                text(format!("{verb}  ·  {}", target.label()))
                                    .color(color)
                                    .size(13)
                            )
                            .width(Fill)
                            .style(ui::quiet)
                            .on_press(Message::Edit(Action::Select(target, index))),
                            control("Undo", Action::Undo(target)).style(ui::quiet)
                        ]
                        .align_y(Center),
                    );
                }
                (
                    bar,
                    row![
                        left,
                        container(scrollable(panel).height(Fill))
                            .width(338)
                            .style(ui::surface(ui::PANEL))
                    ]
                    .height(Fill)
                    .into(),
                )
            }
        };
        column![
            container(bar)
                .padding([13, 18])
                .width(Fill)
                .style(ui::surface(ui::PANEL)),
            ui::divider(),
            body
        ]
        .height(Fill)
        .into()
    }

    fn form<'a>(&'a self, target: Target, index: usize, rows: &'a [Row]) -> Element<'a, Message> {
        let original = target.original(rows);
        let draft = self.pending.get(&target);
        let mut title =
            row![text(target.label()).size(18).font(ui::BOLD), space().width(Fill)].align_y(Center);
        if draft.is_some_and(|d| d.deleted) {
            return column![
                title,
                text("Marked for deletion").size(14).color(ui::RED),
                control("Undo deletion", Action::Undo(target))
            ]
            .spacing(12)
            .into();
        }
        if original.is_some() {
            title = title
                .push(ui::action(Icon::Trash, "Delete row", Message::Edit(Action::Delete)).style(ui::danger));
        }
        let info = &self.columns[index];
        let value_at = |i: usize| {
            draft
                .and_then(|d| d.fields.get(&i))
                .or_else(|| original.and_then(|r| r.get(i)))
        };
        let selected = value_at(index);
        let mut form = column![
            title,
            text(format!("{}  ·  {}", info.name, info.data_type))
                .size(13)
                .color(ui::SOFT)
        ]
        .spacing(10);
        if self.writable(target, index, rows) {
            let placeholder = match selected {
                None => "Default",
                Some(Value::Null) => "NULL",
                _ => "Empty string",
            };
            let value = selected.map(Value::to_text).unwrap_or_default();
            form = form
                .push(
                    text_input(placeholder, &value)
                        .id("edit-value")
                        .padding(9)
                        .size(15)
                        .style(ui::input)
                        .on_input(|s| Message::Edit(Action::Set(Value::Text(s)))),
                )
                .push(
                    row![
                        control("Empty", Action::Set(Value::Text(String::new()))),
                        control("NULL", Action::Set(Value::Null)),
                        control(
                            if original.is_some() { "Revert" } else { "Default" },
                            Action::Reset
                        )
                    ]
                    .spacing(6),
                );
        } else {
            form = form.push(
                text(if info.primary_key {
                    "Primary keys are read-only."
                } else {
                    "Binary and multiline fields are read-only."
                })
                .size(13)
                .color(ui::MUTED),
            );
        }
        let mut fields = Column::new().spacing(2);
        for (i, column) in self.columns.iter().enumerate() {
            let changed = draft.is_some_and(|d| d.fields.contains_key(&i));
            let color = if changed {
                ui::ORANGE
            } else if index == i {
                ui::ACCENT
            } else {
                ui::SOFT
            };
            let preview = match value_at(i) {
                None => "Default".into(),
                Some(Value::Text(s)) if s.is_empty() => "''".into(),
                Some(v) => v.preview(21).into_owned(),
            };
            fields = fields.push(
                button(
                    row![
                        text(&column.name).width(Fill).size(13).color(color),
                        text(preview).size(13).color(color)
                    ]
                    .spacing(6),
                )
                .width(Fill)
                .padding(7)
                .style(if i == index { ui::selected } else { ui::quiet })
                .on_press(Message::Edit(Action::Select(target, i))),
            );
        }
        form.push(fields).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    fn editor() -> Editing {
        let table = TableRef {
            name: "items".into(),
            schema: None,
        };
        let columns = ["id", "name"].map(|name| ColumnInfo {
            name: name.into(),
            data_type: "TEXT".into(),
            nullable: true,
            primary_key: name == "id",
        });
        Editing::new(DriverKind::Sqlite, table, columns.to_vec())
    }

    #[test]
    fn undo_delete_restores_edits_and_revert_clears_them() {
        let mut editing = editor();
        let rows = [vec![Value::Int(1), Value::Null]];
        let target = Target::Existing(0);
        editing.update(Select(target, 0), &rows);
        editing.update(Set(Value::Text("2".into())), &rows);
        assert!(editing.pending.is_empty());
        editing.update(Select(target, 1), &rows);
        editing.update(Set(Value::Text(String::new())), &rows);
        assert_eq!(editing.changed(0, 1), Some(&Value::Text(String::new())));
        editing.update(Delete, &rows);
        assert!(editing.deleted(0));
        editing.update(Undo(target), &rows);
        assert_eq!(editing.changed(0, 1), Some(&Value::Text(String::new())));
        editing.update(Reset, &rows);
        assert!(editing.pending.is_empty());
        assert_eq!(rows[0][1], Value::Null);
    }

    #[test]
    fn only_a_reviewed_snapshot_can_be_applied_once() {
        let mut editing = editor();
        editing.update(Add, &[]);
        editing.update(Set(Value::Null), &[]);
        assert!(matches!(editing.update(Commit, &[]), Effect::Stay));
        editing.update(Review, &[]);
        editing.update(Set(Value::Text("ignored".into())), &[]);
        let Effect::Apply(plan) = editing.update(Commit, &[]) else {
            panic!("expected a reviewed plan")
        };
        assert_eq!(
            plan.statements(),
            &[r#"INSERT INTO main."items" ("name") VALUES (NULL)"#]
        );
        assert!(matches!(editing.update(Commit, &[]), Effect::Stay));
        editing.failed("conflict".into());
        assert_eq!(editing.pending.len(), 1);
        editing.update(Exit, &[]);
        assert!(matches!(editing.update(Discard, &[]), Effect::Leave));
    }
}
