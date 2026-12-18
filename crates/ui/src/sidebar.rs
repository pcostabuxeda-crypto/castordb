//! Left panel: connection form and schema tree (tables → columns).

use castordb_core::{ColumnInfo, DriverKind, TableInfo, TableKind};
use iced::widget::{
    button, column, container, horizontal_rule, radio, row, scrollable, text, text_input, Column,
};
use iced::{Element, Fill, Padding};

use crate::app::Message;

#[derive(Debug, Clone)]
pub struct ConnectionForm {
    pub kind: DriverKind,
    pub sqlite_path: String,
    pub postgres_url: String,
}

impl Default for ConnectionForm {
    fn default() -> Self {
        Self {
            kind: DriverKind::Sqlite,
            sqlite_path: String::new(),
            postgres_url: String::from("postgres://postgres@localhost:5432/postgres"),
        }
    }
}

#[derive(Debug, Clone)]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected { label: String },
}

#[derive(Debug, Clone)]
pub enum ColumnsState {
    NotLoaded,
    Loading,
    Loaded(Vec<ColumnInfo>),
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct TableNode {
    pub info: TableInfo,
    pub expanded: bool,
    pub columns: ColumnsState,
}

impl TableNode {
    pub fn new(info: TableInfo) -> Self {
        Self {
            info,
            expanded: false,
            columns: ColumnsState::NotLoaded,
        }
    }
}

pub fn view<'a>(
    form: &'a ConnectionForm,
    state: &'a ConnectionState,
    tables: &'a [TableNode],
) -> Element<'a, Message> {
    let busy = matches!(state, ConnectionState::Connecting);

    let kind_picker = row![
        radio(
            "SQLite",
            DriverKind::Sqlite,
            Some(form.kind),
            Message::DriverSelected
        )
        .size(14),
        radio(
            "PostgreSQL",
            DriverKind::Postgres,
            Some(form.kind),
            Message::DriverSelected
        )
        .size(14),
    ]
    .spacing(16);

    let target: Element<'a, Message> = match form.kind {
        DriverKind::Sqlite => row![
            text_input("path/to/database.db", &form.sqlite_path)
                .on_input(Message::SqlitePathChanged)
                .on_submit(Message::Connect)
                .size(13),
            button(text("…").size(13)).on_press(Message::BrowseSqlite),
        ]
        .spacing(4)
        .into(),
        DriverKind::Postgres => text_input("postgres://user:pass@host:5432/db", &form.postgres_url)
            .on_input(Message::PostgresUrlChanged)
            .on_submit(Message::Connect)
            .size(13)
            .into(),
    };

    let connected = matches!(state, ConnectionState::Connected { .. });
    let actions = row![
        button(text(if busy { "Connecting…" } else { "Connect" }).size(13))
            .on_press_maybe((!busy).then_some(Message::Connect)),
        button(text("Disconnect").size(13))
            .style(button::secondary)
            .on_press_maybe(connected.then_some(Message::Disconnect)),
        button(text("Refresh").size(13))
            .style(button::secondary)
            .on_press_maybe(connected.then_some(Message::RefreshTables)),
    ]
    .spacing(8);

    let status = match state {
        ConnectionState::Disconnected => text("Not connected").size(12),
        ConnectionState::Connecting => text("Connecting…").size(12),
        ConnectionState::Connected { label } => text(format!("● {label}")).size(12),
    };

    let header = column![text("Connection").size(16), kind_picker, target, actions, status].spacing(8);

    column![
        header,
        horizontal_rule(1),
        scrollable(table_tree(tables)).height(Fill)
    ]
    .spacing(10)
    .padding(10)
    .into()
}

fn table_tree(tables: &[TableNode]) -> Element<'_, Message> {
    let mut list = Column::new().spacing(1).padding([0, 8]);
    for (index, node) in tables.iter().enumerate() {
        let marker = if node.expanded { "-" } else { "+" };
        let suffix = match node.info.kind {
            TableKind::View => "  (view)",
            TableKind::Table => "",
        };
        let label = format!("{marker} {}{suffix}", node.info.table.display_name());
        list = list.push(
            button(text(label).size(13))
                .style(button::text)
                .padding([2, 4])
                .width(Fill)
                .on_press(Message::ToggleTable(index)),
        );
        if node.expanded {
            list = list.push(container(columns_view(&node.columns)).padding(Padding {
                top: 0.0,
                right: 0.0,
                bottom: 4.0,
                left: 20.0,
            }));
        }
    }
    list.into()
}

fn columns_view(state: &ColumnsState) -> Element<'_, Message> {
    match state {
        ColumnsState::NotLoaded | ColumnsState::Loading => text("loading…").size(12).into(),
        ColumnsState::Failed(error) => text(error.as_str()).size(12).into(),
        ColumnsState::Loaded(columns) if columns.is_empty() => text("(no columns)").size(12).into(),
        ColumnsState::Loaded(columns) => columns
            .iter()
            .fold(Column::new().spacing(1), |list, column| {
                let pk = if column.primary_key { " pk" } else { "" };
                let null = if column.nullable { "" } else { " not null" };
                list.push(
                    row![
                        text(column.name.as_str()).size(12).width(Fill),
                        text(format!("{}{null}{pk}", column.data_type.to_lowercase())).size(11),
                    ]
                    .spacing(6),
                )
            })
            .into(),
    }
}
