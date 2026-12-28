//! Full-window form that creates or changes a table, with the SQL that it runs.
use std::fmt;
use std::sync::Arc;

use castordb_core::design::{self, Column as Field, Design, Existing, Index};
use castordb_core::engine::{EngineHandle, QueryId};
use castordb_core::schema::Schema;
use castordb_core::structure::Structure;
use castordb_core::{DriverKind, TableRef};
use iced::widget::{
    button, checkbox, column, container, row, scrollable, space, stack, text, text_editor, text_input,
    Column, Row,
};
use iced::{Center, Element, Fill, Font, Task};

use crate::app::Message;
use crate::design::{self as ui, Icon};
use crate::highlighter::{self, SqlHighlighter};

pub const NAME: &str = "designer-name";

#[derive(Clone, Debug)]
pub enum Action {
    Create,
    Modify(TableRef, Arc<Structure>),
    Close,
    Edit(Edit),
    /// Move and select in the SQL.
    Sql(text_editor::Action),
    Copy,
    Run,
    Stop,
    Done(Result<(), String>),
}

#[derive(Clone, Debug)]
pub enum Edit {
    Table(String),
    Schema(String),
    AddColumn,
    Name(usize, String),
    Type(usize, String),
    Nullable(usize, bool),
    PrimaryKey(usize, bool),
    Default(usize, String),
    References(usize, Link),
    /// Drop a column or keep it after all.
    Drop(usize, bool),
    AddIndex,
    RemoveIndex(usize),
    IndexName(usize, String),
    IndexUnique(usize, bool),
    IndexAdd(usize, usize),
    IndexRemove(usize, usize),
    DropKey(usize, bool),
    DropIndex(usize, bool),
}

/// The column that a foreign key points to.
#[derive(Clone, Debug, PartialEq)]
pub struct Link(Option<(TableRef, String)>);

impl fmt::Display for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some((table, column)) => write!(f, "{}.{column}", table.display_name()),
            None => f.write_str("None"),
        }
    }
}

/// A column of an index, with its name for the list.
#[derive(Clone, PartialEq)]
struct Position(usize, String);

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.1)
    }
}

fn msg(action: Action) -> Message {
    Message::Designer(action)
}

fn edit(edit: Edit) -> Message {
    msg(Action::Edit(edit))
}

enum State {
    Editing,
    Running(#[allow(dead_code)] iced::task::Handle),
    Failed(String),
}

pub struct View {
    /// The request for the schema.
    pub id: QueryId,
    /// `None` until the columns of the table arrive, or why they did not.
    design: Result<Design, String>,
    /// The table to change, before its columns arrive.
    waiting: Option<(DriverKind, TableRef, Arc<Structure>)>,
    schemas: Vec<String>,
    links: Vec<Link>,
    /// The SQL that would run, or what is missing.
    script: Result<String, String>,
    sql: text_editor::Content,
    /// Escape does not close a form with changes.
    pub touched: bool,
    state: State,
}

impl View {
    pub fn create(id: QueryId, kind: DriverKind, tables: impl Iterator<Item = TableRef>) -> Self {
        let mut schemas: Vec<String> = tables.filter_map(|table| table.schema).collect();
        schemas.sort();
        schemas.dedup();
        let mut view = Self::new(id, Ok(Design::create(kind, None)));
        view.schemas = schemas;
        view.write();
        view
    }

    pub fn modify(id: QueryId, kind: DriverKind, table: TableRef, structure: Arc<Structure>) -> Self {
        let mut view = Self::new(id, Err("Reading the columns…".into()));
        view.waiting = Some((kind, table, structure));
        view
    }

    fn new(id: QueryId, design: Result<Design, String>) -> Self {
        Self {
            id,
            design,
            waiting: None,
            schemas: Vec::new(),
            links: Vec::new(),
            script: Ok(String::new()),
            sql: text_editor::Content::new(),
            touched: false,
            state: State::Editing,
        }
    }

    pub fn loaded(&mut self, result: Result<Arc<Schema>, String>) {
        let schema = match result {
            Ok(schema) => schema,
            Err(error) => {
                if self.waiting.take().is_some() {
                    self.design = Err(error);
                }
                return;
            }
        };
        self.links = vec![Link(None)];
        for entity in &schema.tables {
            let mut keys = entity.columns.iter().filter(|column| column.primary_key);
            // Only a key of one column can be the target of one column.
            if let (Some(key), None) = (keys.next(), keys.next()) {
                self.links
                    .push(Link(Some((entity.table.clone(), key.name.clone()))));
            }
        }
        if let Some((kind, table, structure)) = self.waiting.take() {
            let entity = schema.tables.iter().find(|entity| entity.table == table);
            self.design = match entity {
                Some(entity) => Ok(Design::modify(kind, table, &entity.columns, &structure)),
                None => Err("This table no longer exists. Refresh the tables.".into()),
            };
            self.write();
        }
    }

    #[cfg(test)]
    pub fn link(&self, name: &str) -> Option<Link> {
        let is = |link: &&Link| link.0.as_ref().is_some_and(|(table, _)| table.name == name);
        self.links.iter().find(is).cloned()
    }

    pub fn design(&self) -> Option<&Design> {
        self.design.as_ref().ok()
    }

    pub fn running(&self) -> bool {
        matches!(self.state, State::Running(_))
    }

    pub fn update(&mut self, action: Action, engine: Option<EngineHandle>) -> Task<Message> {
        match action {
            Action::Edit(edit) if !self.running() => {
                if let Ok(design) = &mut self.design {
                    apply(design, edit);
                    self.touched = true;
                    self.state = State::Editing;
                    self.write();
                }
            }
            Action::Sql(action) if !action.is_edit() => self.sql.perform(action),
            Action::Copy => return iced::clipboard::write(self.sql.text()),
            Action::Run if self.ready() => {
                if let (Some(engine), Ok(script)) = (engine, self.script.clone()) {
                    let run = async move {
                        let result = design::run(engine, script).await;
                        result.map_err(|error| error.to_string())
                    };
                    let (task, handle) = Task::perform(run, |result| msg(Action::Done(result))).abortable();
                    // Dropping it cancels the statement.
                    self.state = State::Running(handle.abort_on_drop());
                    return task;
                }
            }
            Action::Stop if self.running() => self.failed("Stopped."),
            Action::Done(Err(error)) if self.running() => self.failed(&error),
            _ => {}
        }
        Task::none()
    }

    fn failed(&mut self, error: &str) {
        let kept = matches!(
            self.design().map(Design::kind),
            Some(DriverKind::Oracle | DriverKind::ClickHouse)
        );
        let note = if kept {
            " The statements before the one that failed stay. Close this form and open it again to go on."
        } else {
            " Nothing changed."
        };
        self.state = State::Failed(format!("{}.{note}", error.trim_end_matches('.')));
    }

    fn ready(&self) -> bool {
        !self.running() && self.script.as_ref().is_ok_and(|script| !script.is_empty())
    }

    /// Writes the SQL again after a change.
    fn write(&mut self) {
        if let Ok(design) = &self.design {
            self.script = design.script();
            self.sql = text_editor::Content::with_text(self.script.as_deref().unwrap_or_default());
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let title = match self.design().map(Design::table) {
            Some(None) => "New table".into(),
            Some(Some(table)) => format!("Modify {}", table.display_name()),
            None => "Modify table".into(),
        };
        let bar = row![
            Icon::Table.draw(20.0, ui::ACCENT),
            text(title).font(ui::BOLD).size(17),
            space().width(Fill),
            ui::action(Icon::Close, "Close", msg(Action::Close)),
        ]
        .align_y(Center)
        .spacing(10);
        let body: Element<'_, Message> = match &self.design {
            Err(note) => container(text(note).color(ui::SOFT)).center(Fill).into(),
            Ok(design) => column![
                scrollable(container(self.form(design)).padding(16)).height(Fill),
                ui::divider(),
                self.review(design)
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

    fn form<'a>(&'a self, design: &'a Design) -> Element<'a, Message> {
        let mut name = row![field("Table name", &design.name, Edit::Table).id(NAME).width(320)]
            .spacing(10)
            .align_y(Center);
        if design.table().is_none() && !self.schemas.is_empty() {
            name = name.push(
                ui::pick_list(&self.schemas[..], design.schema.clone(), |schema| {
                    edit(Edit::Schema(schema))
                })
                .placeholder("Default schema")
                .text_size(13),
            );
        }
        let mut columns = Column::new().spacing(6).push(
            row![
                head("COLUMN").width(Fill),
                head("TYPE").width(Fill),
                head("DEFAULT").width(150),
                head("NULL").width(44),
                head("KEY").width(44),
                head("REFERENCES").width(190),
                space().width(26),
            ]
            .spacing(8),
        );
        for (index, column) in design.columns.iter().enumerate() {
            // One that was never added leaves no trace.
            if !column.dropped || column.original.is_some() {
                columns = columns.push(self.column(design, index, column));
            }
        }
        let mut form = column![
            name,
            columns,
            ui::action(Icon::Plus, "Add column", edit(Edit::AddColumn)).style(ui::secondary)
        ]
        .spacing(16);
        if !design.keys.is_empty() {
            form = form.push(existing(
                "KEYS",
                &design.keys,
                design.can_drop_keys(),
                Edit::DropKey,
            ));
        }
        if !design.indexes.is_empty() {
            form = form.push(existing("INDEXES", &design.indexes, true, Edit::DropIndex));
        }
        if design.can_index() {
            let mut list = Column::new().spacing(8);
            if !design.new_indexes.is_empty() {
                list = list.push(ui::heading("NEW INDEXES"));
            }
            for (at, index) in design.new_indexes.iter().enumerate() {
                list = list.push(new_index(design, at, index));
            }
            form = form.push(
                list.push(ui::action(Icon::Plus, "Add index", edit(Edit::AddIndex)).style(ui::secondary)),
            );
        }
        form.into()
    }

    fn column<'a>(&'a self, design: &'a Design, at: usize, column: &'a Field) -> Element<'a, Message> {
        if column.dropped {
            let label = format!("{} is dropped with its data", column.name);
            return row![
                text(label).size(13).color(ui::RED).width(Fill),
                ui::action(Icon::Refresh, "Keep", edit(Edit::Drop(at, false)))
            ]
            .align_y(Center)
            .into();
        }
        let change = design.can_change(column);
        let data_type = if change {
            field("Type", &column.data_type, move |text| Edit::Type(at, text))
        } else {
            text_input("", &column.data_type)
                .style(ui::input)
                .size(13)
                .padding(8)
        };
        // The list is as wide as its button, so the button lies behind the text.
        let data_type: Element<'_, Message> = if change {
            let types = ui::pick_list(design::types(design.kind()), None::<&str>, move |data_type| {
                edit(Edit::Type(at, data_type.into()))
            })
            .placeholder("")
            .text_size(13)
            .padding(8)
            .width(Fill);
            stack![types, row![data_type, space().width(30)]].into()
        } else {
            data_type.into()
        };
        let default: Element<'_, Message> = if column.original.is_none() {
            field("", &column.default, move |text| Edit::Default(at, text))
                .width(150)
                .into()
        } else {
            space().width(150).into()
        };
        let key = design.can_set_primary_key();
        // ClickHouse has it in the type.
        let nullable = change && design.kind() != DriverKind::ClickHouse && !(key && column.primary_key);
        let tick = |on: bool, enabled: bool, change: fn(usize, bool) -> Edit| {
            container(
                checkbox(on)
                    .size(16)
                    .on_toggle_maybe(enabled.then_some(move |on| edit(change(at, on)))),
            )
            .width(44)
        };
        let references: Element<'_, Message> = if design.can_reference(column) {
            ui::pick_list(
                &self.links[..],
                Some(Link(column.references.clone())),
                move |link| edit(Edit::References(at, link)),
            )
            .text_size(13)
            .width(190)
            .into()
        } else {
            space().width(190).into()
        };
        row![
            field("Name", &column.name, move |text| Edit::Name(at, text)),
            container(data_type).width(Fill),
            default,
            tick(
                column.nullable && !(key && column.primary_key),
                nullable,
                Edit::Nullable
            ),
            tick(column.primary_key, key, Edit::PrimaryKey),
            references,
            ui::tool(Icon::Trash, "Drop column", edit(Edit::Drop(at, true))),
        ]
        .spacing(8)
        .align_y(Center)
        .into()
    }

    fn review<'a>(&'a self, design: &'a Design) -> Element<'a, Message> {
        let lost = design.lost();
        let (note, color) = match (&self.state, &self.script) {
            (State::Failed(error), _) => (error.clone(), ui::RED),
            (State::Running(_), _) => ("Running…".into(), ui::SOFT),
            (_, Err(missing)) => (missing.clone(), ui::ORANGE),
            (_, Ok(script)) if script.is_empty() => ("No changes yet.".into(), ui::SOFT),
            _ if !lost.is_empty() => {
                let lost = lost.join(", ");
                (format!("The data in {lost} is lost for good."), ui::RED)
            }
            _ => ("This is what runs.".into(), ui::SOFT),
        };
        let run = if self.running() {
            ui::action(Icon::Stop, "Stop", msg(Action::Stop)).style(ui::secondary)
        } else {
            let label = if design.table().is_none() {
                "Create table"
            } else {
                "Apply changes"
            };
            button(text(label).size(13).font(ui::BOLD))
                .padding([9, 16])
                .style(if lost.is_empty() { ui::primary } else { ui::danger })
                .on_press_maybe(self.ready().then_some(msg(Action::Run)))
        };
        let bar = row![
            ui::heading("SQL"),
            text(note)
                .size(13)
                .color(color)
                .width(Fill)
                .wrapping(text::Wrapping::WordOrGlyph),
            ui::action(Icon::Copy, "Copy SQL", msg(Action::Copy)).style(ui::secondary),
            run
        ]
        .spacing(12)
        .align_y(Center);
        let sql = ui::whole_rows(12, 13.0 * 1.3, |padding| {
            text_editor(&self.sql)
                .height(Fill)
                .padding(padding)
                .size(13)
                .font(Font::MONOSPACE)
                .on_action(|action| msg(Action::Sql(action)))
                .highlight_with::<SqlHighlighter>(Default::default(), highlighter::format)
                .into()
        })
        .height(190);
        column![container(bar).padding([10, 16]), sql].into()
    }
}

fn head(label: &str) -> container::Container<'_, Message> {
    container(ui::heading(label))
}

fn field<'a>(
    hint: &str,
    value: &str,
    change: impl Fn(String) -> Edit + 'a,
) -> text_input::TextInput<'a, Message> {
    text_input(hint, value)
        .style(ui::input)
        .size(13)
        .padding(8)
        .on_input(move |text| edit(change(text)))
}

/// Keys or indexes of the table, which can be dropped.
fn existing<'a>(
    title: &'static str,
    items: &'a [Existing],
    can_drop: bool,
    change: fn(usize, bool) -> Edit,
) -> Element<'a, Message> {
    let mut list = Column::new().spacing(6).push(ui::heading(title));
    for (at, Existing { item, dropped }) in items.iter().enumerate() {
        let label = format!("{}  {}", item.name, item.detail);
        let label = text(label.trim().to_owned())
            .size(13)
            .wrapping(text::Wrapping::WordOrGlyph)
            .color_maybe(dropped.then(|| ui::RED.get()));
        let mut line = Row::new().spacing(10).align_y(Center).push(label);
        if can_drop {
            line = line.push(if *dropped {
                ui::action(Icon::Refresh, "Keep", edit(change(at, false)))
            } else {
                ui::action(Icon::Trash, "Drop", edit(change(at, true)))
            });
        }
        list = list.push(line);
    }
    list.into()
}

fn new_index<'a>(design: &'a Design, at: usize, index: &'a Index) -> Element<'a, Message> {
    let mut line = row![
        field("Index name", &index.name, move |text| Edit::IndexName(at, text)).width(240),
        checkbox(index.unique)
            .label("Unique")
            .size(15)
            .text_size(13)
            .on_toggle(move |unique| edit(Edit::IndexUnique(at, unique))),
    ]
    .spacing(10)
    .align_y(Center);
    let kept = |position: usize| design.columns.get(position).filter(|column| !column.dropped);
    for (place, column) in index.columns.iter().enumerate() {
        if let Some(column) = kept(*column) {
            line = line.push(
                ui::action(Icon::Close, &column.name, edit(Edit::IndexRemove(at, place)))
                    .style(ui::secondary),
            );
        }
    }
    let free: Vec<Position> = (0..design.columns.len())
        .filter(|position| !index.columns.contains(position))
        .filter_map(|position| Some(Position(position, kept(position)?.name.clone())))
        .collect();
    line.push(
        ui::pick_list(free, None::<Position>, move |position| {
            edit(Edit::IndexAdd(at, position.0))
        })
        .placeholder("Add a column")
        .text_size(13),
    )
    .push(ui::tool(Icon::Trash, "Remove index", edit(Edit::RemoveIndex(at))))
    .into()
}

fn apply(design: &mut Design, edit: Edit) {
    let kind = design.kind();
    let column = |design: &mut Design, at: usize, change: &dyn Fn(&mut Field)| {
        if let Some(column) = design.columns.get_mut(at) {
            change(column);
        }
    };
    let index = |design: &mut Design, at: usize, change: &dyn Fn(&mut Index)| {
        if let Some(index) = design.new_indexes.get_mut(at) {
            change(index);
        }
    };
    match edit {
        Edit::Table(name) => design.name = name,
        Edit::Schema(schema) => design.schema = Some(schema),
        Edit::AddColumn => {
            let text = design::types(kind).iter().find(|name| {
                let name = name.to_lowercase();
                name.contains("char") || name.contains("text") || name == "string"
            });
            design.columns.push(Field {
                data_type: text.copied().unwrap_or_default().into(),
                nullable: true,
                ..Field::default()
            });
        }
        Edit::Name(at, name) => column(design, at, &|c| c.name.clone_from(&name)),
        Edit::Type(at, data_type) => column(design, at, &|c| c.data_type.clone_from(&data_type)),
        Edit::Nullable(at, nullable) => column(design, at, &|c| c.nullable = nullable),
        Edit::PrimaryKey(at, key) => column(design, at, &|c| c.primary_key = key),
        Edit::Default(at, default) => column(design, at, &|c| c.default.clone_from(&default)),
        Edit::References(at, link) => column(design, at, &|c| c.references.clone_from(&link.0)),
        Edit::Drop(at, dropped) => column(design, at, &|c| c.dropped = dropped),
        Edit::AddIndex => design.new_indexes.push(Index::default()),
        Edit::RemoveIndex(at) => {
            if at < design.new_indexes.len() {
                design.new_indexes.remove(at);
            }
        }
        Edit::IndexName(at, name) => index(design, at, &|i| i.name.clone_from(&name)),
        Edit::IndexUnique(at, unique) => index(design, at, &|i| i.unique = unique),
        Edit::IndexAdd(at, position) => index(design, at, &|i| i.columns.push(position)),
        Edit::IndexRemove(at, place) => index(design, at, &|i| {
            if place < i.columns.len() {
                i.columns.remove(place);
            }
        }),
        Edit::DropKey(at, dropped) => {
            if let Some(key) = design.keys.get_mut(at) {
                key.dropped = dropped;
            }
        }
        Edit::DropIndex(at, dropped) => {
            if let Some(index) = design.indexes.get_mut(at) {
                index.dropped = dropped;
            }
        }
    }
}
