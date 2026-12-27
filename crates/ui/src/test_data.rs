//! Full-window form that adds invented rows to a table.
use std::sync::Arc;

use castordb_core::engine::QueryId;
use castordb_core::fake::{Field, Maker, Plan, Status, MAX_ROWS};
use castordb_core::schema::Schema;
use castordb_core::structure::Structure;
use castordb_core::{DriverKind, TableRef};
use iced::widget::{button, column, container, pick_list, row, scrollable, space, text, text_input, Column};
use iced::{Center, Element, Fill};

use crate::app::Message;
use crate::design::{self as ui, Icon};

pub const ROWS: &str = "test-data-rows";

#[derive(Clone, Debug)]
pub enum Action {
    Open(TableRef, Arc<Structure>),
    Close,
    Rows(String),
    Choose(usize, Maker),
    Run,
    Stop,
}

fn msg(action: Action) -> Message {
    Message::TestData(action)
}

pub struct View {
    /// The request for the schema, and then the one that adds the rows.
    pub id: QueryId,
    pub table: TableRef,
    kind: DriverKind,
    structure: Arc<Structure>,
    /// Why there is no plan yet, or none at all.
    plan: Result<Plan, String>,
    examples: Vec<String>,
    rows: String,
    status: Option<Status>,
    /// Some rows were added.
    pub added: bool,
    /// Escape does not close a form with choices.
    pub touched: bool,
}

impl View {
    pub fn new(id: QueryId, kind: DriverKind, table: TableRef, structure: Arc<Structure>) -> Self {
        Self {
            id,
            table,
            kind,
            structure,
            plan: Err("Reading the columns…".into()),
            examples: Vec::new(),
            rows: "1000".into(),
            status: None,
            added: false,
            touched: false,
        }
    }

    pub fn loaded(&mut self, result: Result<Arc<Schema>, String>) {
        self.plan = result.and_then(|schema| Plan::new(self.kind, &self.table, &schema, &self.structure));
        self.write();
    }

    fn write(&mut self) {
        self.examples = self.plan.as_ref().map(Plan::examples).unwrap_or_default();
    }

    pub fn edit(&mut self, action: Action) {
        if self.running() {
            return;
        }
        match action {
            Action::Rows(rows) => self.rows = rows,
            Action::Choose(at, maker) => {
                if let Some(field) = self.plan.as_mut().ok().and_then(|plan| plan.fields.get_mut(at)) {
                    field.maker = maker;
                    self.touched = true;
                }
                self.write();
            }
            _ => return,
        }
        self.status = None;
    }

    pub fn running(&self) -> bool {
        matches!(self.status, Some(Status::Running(_)))
    }

    /// How many rows to add, or what is missing.
    fn count(&self) -> Result<u64, String> {
        let plan = self.plan.as_ref().map_err(String::clone)?;
        if plan.fields.iter().all(|field| field.maker == Maker::Default) {
            return Err("Choose what to write in one column at least.".into());
        }
        let digits = self.rows.trim().replace([',', '.', ' '], "");
        let count = digits.parse().ok().filter(|count| (1..=MAX_ROWS).contains(count));
        count.ok_or_else(|| format!("Write a number of rows from 1 to {}.", thousands(MAX_ROWS)))
    }

    /// What to ask the engine, if the form is complete.
    pub fn request(&self) -> Option<(Arc<Plan>, u64)> {
        let rows = self.count().ok().filter(|_| !self.running())?;
        Some((Arc::new(self.plan.as_ref().ok()?.clone()), rows))
    }

    pub fn update(&mut self, status: Status) {
        self.added |= matches!(status, Status::Done(_)) || self.kind == DriverKind::ClickHouse;
        self.status = Some(status);
    }

    pub fn view(&self) -> Element<'_, Message> {
        let mut close = ui::action(Icon::Close, "Close", msg(Action::Close));
        if self.running() {
            close = close.on_press_maybe(None);
        }
        let bar = row![
            Icon::Table.draw(20.0, ui::ACCENT),
            text("Add test data").font(ui::BOLD).size(17),
            text(self.table.display_name()).size(15).color(ui::SOFT),
            space().width(Fill),
            close,
        ]
        .align_y(Center)
        .spacing(10);
        let body: Element<'_, Message> = match &self.plan {
            Err(note) => container(text(note).color(ui::SOFT)).center(Fill).into(),
            Ok(plan) => column![
                container(self.run()).padding(16),
                container(scrollable(self.columns(plan)).width(Fill).height(Fill)).padding([0, 16]),
                ui::divider(),
                container(
                    text("Every row is invented. The rows already in the table do not change.")
                        .size(12)
                        .color(ui::MUTED)
                )
                .padding([9, 16]),
            ]
            .into(),
        };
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

    fn run(&self) -> Element<'_, Message> {
        let count = self.count();
        let (note, color) = match (&self.status, &count) {
            (Some(status), _) => (
                self.summary(status),
                match status {
                    Status::Failed(_) => ui::RED,
                    Status::Done(_) => ui::ACCENT,
                    _ => ui::SOFT,
                },
            ),
            (None, Err(missing)) => (missing.clone(), ui::ORANGE),
            (None, Ok(_)) => ("Look at the examples, then add the rows.".into(), ui::SOFT),
        };
        let run = if self.running() {
            ui::action(Icon::Stop, "Stop", msg(Action::Stop)).style(ui::secondary)
        } else {
            button(text("Add rows").size(13).font(ui::BOLD))
                .padding([9, 16])
                .style(ui::primary)
                .on_press_maybe(count.is_ok().then_some(msg(Action::Run)))
        };
        row![
            text_input("Rows", &self.rows)
                .id(ROWS)
                .style(ui::input)
                .size(13)
                .padding(8)
                .width(110)
                .on_input_maybe((!self.running()).then_some(|rows| msg(Action::Rows(rows))))
                .on_submit(msg(Action::Run)),
            text("rows").size(13),
            text(note)
                .size(13)
                .color(color)
                .width(Fill)
                .wrapping(text::Wrapping::WordOrGlyph),
            run
        ]
        .spacing(12)
        .align_y(Center)
        .into()
    }

    fn columns<'a>(&'a self, plan: &'a Plan) -> Element<'a, Message> {
        let head = |label| container(ui::heading(label));
        let mut list = Column::new().spacing(8).push(
            row![
                head("COLUMN").width(200),
                head("WHAT TO WRITE").width(220),
                head("EXAMPLES").width(Fill),
            ]
            .spacing(12),
        );
        for (at, (field, example)) in plan.fields.iter().zip(&self.examples).enumerate() {
            list = list.push(self.column(at, field, example));
        }
        list.into()
    }

    fn column<'a>(&'a self, at: usize, field: &'a Field, example: &'a str) -> Element<'a, Message> {
        let name = column![
            text(&field.name).size(13).wrapping(text::Wrapping::WordOrGlyph),
            text(&field.data_type).size(12).color(ui::MUTED)
        ]
        .width(200);
        let maker: Element<'_, Message> = if self.running() || field.choices.len() == 1 {
            text(field.maker.label())
                .size(13)
                .color(ui::SOFT)
                .width(220)
                .into()
        } else {
            pick_list(&field.choices[..], Some(field.maker), move |maker| {
                msg(Action::Choose(at, maker))
            })
            .text_size(13)
            .width(220)
            .into()
        };
        row![
            name,
            maker,
            text(example)
                .size(13)
                .color(ui::SOFT)
                .width(Fill)
                .wrapping(text::Wrapping::WordOrGlyph)
        ]
        .spacing(12)
        .align_y(Center)
        .into()
    }

    fn summary(&self, status: &Status) -> String {
        // It has no transactions.
        let kept = self.kind == DriverKind::ClickHouse;
        let after = if kept {
            "The rows already sent stay."
        } else {
            "No rows were added."
        };
        match status {
            Status::Running(rows) => format!("Adding rows. {} written…", thousands(*rows)),
            Status::Done(1) => "1 row added.".into(),
            Status::Done(rows) => format!("{} rows added.", thousands(*rows)),
            Status::Cancelled => format!("Stopped. {after}"),
            Status::Failed(error) => format!("{}. {after}", error.trim_end_matches('.')),
        }
    }
}

fn thousands(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}
