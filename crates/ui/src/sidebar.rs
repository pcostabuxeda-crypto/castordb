//! Left panel: saved connections, the connection form and the schema tree
//! (tables → columns).

use castordb_core::{ColumnInfo, DriverKind, TableInfo, TableKind};
use iced::widget::{button, column, container, row, rule, scrollable, space, text, Column};
use iced::{Element, Fill, Font, Padding};

use crate::app::Message;
use crate::connection_form::ConnectionForm;
use crate::profiles::Profile;

const SAVED_LIST_MAX_HEIGHT: f32 = 180.0;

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

/// Everything the sidebar renders, borrowed from the app state.
pub struct SidebarView<'a> {
    pub profiles: &'a [Profile],
    pub pending_delete: Option<&'a str>,
    pub form: &'a ConnectionForm,
    pub form_open: bool,
    pub state: &'a ConnectionState,
    pub tables: &'a [TableNode],
}

impl<'a> SidebarView<'a> {
    pub fn view(self) -> Element<'a, Message> {
        let busy = matches!(self.state, ConnectionState::Connecting);
        let connected = matches!(self.state, ConnectionState::Connected { .. });

        let header = row![
            text("Connections").size(16).width(Fill),
            button(text("New").size(12))
                .style(button::secondary)
                .on_press(Message::NewProfile),
        ]
        .align_y(iced::Center);

        let form: Element<'a, Message> = if self.form_open {
            self.form.view(busy)
        } else {
            button(text("Show connection settings").size(12))
                .style(button::text)
                .padding([2, 0])
                .on_press(Message::ToggleConnectionForm)
                .into()
        };

        let status = match self.state {
            ConnectionState::Disconnected => text("Not connected").size(12),
            ConnectionState::Connecting => text("Connecting…").size(12),
            ConnectionState::Connected { label } => text(format!("● {label}")).size(12),
        };
        let session = row![
            status.width(Fill),
            button(text("Refresh").size(12))
                .style(button::secondary)
                .on_press_maybe(connected.then_some(Message::RefreshTables)),
            button(text("Disconnect").size(12))
                .style(button::secondary)
                .on_press_maybe(connected.then_some(Message::Disconnect)),
        ]
        .spacing(4)
        .align_y(iced::Center);

        let sample = button(text("Open sample SQLite DB").size(12))
            .style(button::secondary)
            .width(Fill)
            .on_press_maybe((!busy).then_some(Message::OpenSample));

        column![
            header,
            sample,
            self.saved_list(),
            form,
            session,
            rule::horizontal(1),
            scrollable(table_tree(self.tables)).height(Fill),
        ]
        .spacing(10)
        .padding(10)
        .into()
    }

    fn saved_list(&self) -> Element<'a, Message> {
        if self.profiles.is_empty() {
            return text("No saved connections yet. Fill in the form and press Save.")
                .size(11)
                .into();
        }
        let selected = self.form.profile_id.as_deref();
        let list = self
            .profiles
            .iter()
            .fold(Column::new().spacing(2), |list, profile| {
                let id = profile.id.as_str();
                let kind = match profile.kind() {
                    DriverKind::Sqlite => "SQLite",
                    DriverKind::Postgres => "PostgreSQL",
                };
                let open = button(
                    column![
                        text(profile.name.as_str()).size(13),
                        text(format!("{kind} · {}", profile.detail())).size(10),
                    ]
                    .spacing(1),
                )
                .style(if selected == Some(id) {
                    button::subtle
                } else {
                    button::text
                })
                .padding([3, 6])
                .width(Fill)
                .on_press(Message::ProfileConnect(profile.id.clone()));

                let actions: Element<'a, Message> = if self.pending_delete == Some(id) {
                    row![
                        button(text("Delete").size(11))
                            .style(button::danger)
                            .on_press(Message::ConfirmDeleteProfile(profile.id.clone())),
                        button(text("Keep").size(11))
                            .style(button::secondary)
                            .on_press(Message::CancelDeleteProfile),
                    ]
                    .spacing(2)
                    .into()
                } else {
                    row![
                        button(text("Edit").size(11))
                            .style(button::text)
                            .on_press(Message::ProfileEdit(profile.id.clone())),
                        button(text("x").size(11))
                            .style(button::text)
                            .on_press(Message::DeleteProfile(profile.id.clone())),
                    ]
                    .into()
                };
                list.push(row![open, actions].align_y(iced::Center))
            });
        container(scrollable(list))
            .max_height(SAVED_LIST_MAX_HEIGHT)
            .into()
    }
}

fn table_tree(tables: &[TableNode]) -> Element<'_, Message> {
    if tables.is_empty() {
        return space().into();
    }
    let hint = text("Click a table to preview its rows; + shows its columns.").size(11);
    let mut list = Column::new().spacing(1).padding([0, 4]).push(hint);
    for (index, node) in tables.iter().enumerate() {
        let marker = if node.expanded { "-" } else { "+" };
        let suffix = match node.info.kind {
            TableKind::View => "  (view)",
            TableKind::Table => "",
        };
        let expand = button(text(marker).size(13).font(Font::MONOSPACE))
            .style(button::text)
            .padding([2, 4])
            .on_press(Message::ToggleTable(index));
        let open = button(text(format!("{}{suffix}", node.info.table.display_name())).size(13))
            .style(button::text)
            .padding([2, 4])
            .width(Fill)
            .on_press(Message::OpenTable(index));
        list = list.push(row![expand, open].align_y(iced::Center));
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
