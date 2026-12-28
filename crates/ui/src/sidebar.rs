//! Left panel: saved connections, the connection form and the schema tree
//! (tables → columns).

use castordb_core::{ColumnInfo, DriverKind, TableInfo, TableKind, TableRef};
use iced::widget::{button, column, container, mouse_area, row, scrollable, space, text, text_input, Column};
use iced::{Element, Fill, Padding};

use crate::activity;
use crate::app::{data_files, table_menu, Message};
use crate::connection_form::ConnectionForm;
use crate::design::{self as ui, Icon};
use crate::history::History;
use crate::permissions;
use crate::profiles::Profile;
use crate::routines;
use crate::structure;

const SAVED_LIST_MAX_HEIGHT: f32 = 180.0;

#[derive(Debug, Clone)]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected { label: String, kind: DriverKind },
}

impl ConnectionState {
    pub fn driver(&self) -> Option<DriverKind> {
        match self {
            Self::Connected { kind, .. } => Some(*kind),
            _ => None,
        }
    }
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
    pub closed_folders: &'a std::collections::HashSet<String>,
    pub pending_delete: Option<&'a str>,
    pub form: &'a ConnectionForm,
    pub form_open: bool,
    pub state: &'a ConnectionState,
    pub safety: &'a crate::safety::Safety,
    pub tables: &'a [TableNode],
    pub filter: &'a str,
    /// Functions and procedures, while that list is open.
    pub routines: Option<&'a routines::List>,
    pub preview: Option<&'a TableRef>,
    pub history: &'a History,
    /// Show the query history instead of connections and the explorer.
    pub history_open: bool,
}

impl<'a> SidebarView<'a> {
    pub fn view(self) -> Element<'a, Message> {
        let busy = matches!(self.state, ConnectionState::Connecting);
        let brand = container(
            row![ui::logo(29.0), text("CastorDB").size(17).font(ui::BOLD),]
                .align_y(iced::Center)
                .spacing(9),
        )
        .padding([0, 14])
        .align_y(iced::Center)
        .height(44);
        let mut content = column![row![
            ui::heading("CONNECTIONS").width(Fill),
            ui::tool(Icon::Plus, "New connection", Message::NewProfile),
            ui::tool(Icon::Upload, "Import connections", Message::ImportProfiles),
            (!self.profiles.is_empty()).then(|| ui::tool(
                Icon::Download,
                "Export connections",
                Message::ExportProfiles
            )),
            ui::tool(
                Icon::Settings,
                "Toggle connection settings",
                Message::ToggleConnectionForm
            ),
        ]
        .align_y(iced::Center)
        .spacing(4)]
        .spacing(12);

        if !self.profiles.is_empty() {
            content = content.push(self.saved_list());
        }
        if self.form_open {
            content = content.push(self.form.view(busy));
        }
        if let ConnectionState::Connected { label, .. } = self.state {
            let session = row![
                Icon::Database.draw(17.0, self.safety.accent()),
                text(label).size(13).width(Fill),
                ui::tool(Icon::Refresh, "Refresh schema", Message::RefreshTables),
                ui::tool(Icon::Disconnect, "Disconnect", Message::Disconnect)
            ]
            .spacing(6)
            .align_y(iced::Center);
            content = content
                .push(
                    column![
                        session,
                        text(self.safety.label())
                            .size(12)
                            .font(ui::BOLD)
                            .color(self.safety.tint()),
                    ]
                    .spacing(2),
                )
                .push(
                    ui::action(
                        Icon::Diagram,
                        "Schema diagram",
                        Message::Diagram(crate::diagram::Action::Open),
                    )
                    .width(Fill)
                    .style(ui::secondary),
                );
            content = content.push(
                ui::action(
                    Icon::Search,
                    "Find a value",
                    Message::ValueSearch(crate::value_search::Action::Open),
                )
                .width(Fill)
                .style(ui::secondary),
            );
            content = content.push(
                ui::action(
                    Icon::Download,
                    "Back up",
                    Message::Backup(crate::backup::Action::Open),
                )
                .width(Fill)
                .style(ui::secondary),
            );
            content = content.push(
                ui::action(
                    Icon::Chart,
                    "Table sizes",
                    Message::Sizes(crate::sizes::Action::Open),
                )
                .width(Fill)
                .style(ui::secondary),
            );
            if matches!(self.state, ConnectionState::Connected { kind, .. } if activity::available(*kind)) {
                content = content.push(
                    ui::action(
                        Icon::Clock,
                        "Active queries",
                        Message::Activity(activity::Action::Open),
                    )
                    .width(Fill)
                    .style(ui::secondary),
                );
            }
            if matches!(self.state, ConnectionState::Connected { kind, .. } if permissions::available(*kind))
            {
                content = content.push(
                    ui::action(
                        Icon::Key,
                        "Users and permissions",
                        Message::Permissions(permissions::Action::Open),
                    )
                    .width(Fill)
                    .style(ui::secondary),
                );
            }
            if data_files::available(self.state, self.safety.read_only) {
                content = content.push(
                    ui::action(
                        Icon::Folder,
                        "Explore data files",
                        data_files::message(data_files::Action::Open),
                    )
                    .width(Fill)
                    .style(ui::secondary),
                );
            }
            content = content
                .push(ui::divider())
                .push(
                    row![
                        ui::heading("EXPLORER").width(Fill),
                        text(format!("{} objects", self.tables.len()))
                            .size(12)
                            .color(ui::MUTED),
                        (!self.safety.read_only).then(|| {
                            ui::tool(
                                Icon::Plus,
                                "New table",
                                Message::Designer(crate::designer::Action::Create),
                            )
                        })
                    ]
                    .align_y(iced::Center),
                )
                .push(
                    text_input("Filter by name", self.filter)
                        .style(ui::input)
                        .size(13)
                        .padding(8)
                        .on_input(Message::FilterTables),
                )
                .push(
                    matches!(self.state, ConnectionState::Connected { kind, .. } if castordb_core::routines::available(*kind))
                        .then(|| routines::view(self.routines, self.filter)),
                )
                .push(table_tree(self.tables, self.filter, self.preview));
        } else if !self.form_open {
            content = content.push(ui::action(Icon::Plus, "New connection", Message::NewProfile));
        }

        let panels = row![
            panel_button(
                Icon::Database,
                "Explorer",
                !self.history_open,
                Message::ShowHistory(false)
            ),
            panel_button(
                Icon::Clock,
                "History",
                self.history_open,
                Message::ShowHistory(true)
            ),
        ]
        .spacing(6);
        let body: Element<'a, Message> = if self.history_open {
            self.history.view()
        } else {
            content.into()
        };

        let sample = ui::action(Icon::Database, "Open sample SQLite DB", Message::OpenSample)
            .on_press_maybe((!busy).then_some(Message::OpenSample))
            .width(Fill);
        table_menu::pointer(column![
            brand,
            ui::divider(),
            container(panels).padding([8, 14]),
            ui::divider(),
            scrollable(container(body).padding([12, 14]).width(Fill)).height(Fill),
            ui::divider(),
            container(
                column![
                    ui::action(Icon::Code, "SQL snippets", crate::app::snippets::open()).width(Fill),
                    sample
                ]
                .spacing(4)
            )
            .padding(8)
        ])
    }

    /// Connections without a folder come first, then the folders by name.
    fn saved_list(&self) -> Element<'a, Message> {
        let mut folders: Vec<&'a str> = self
            .profiles
            .iter()
            .map(|profile| profile.folder.as_str())
            .collect();
        folders.sort_by_key(|folder| (folder.to_lowercase(), *folder));
        folders.dedup();
        let mut list = Column::new().spacing(2);
        for folder in folders {
            let inside = || {
                self.profiles
                    .iter()
                    .filter(move |profile| profile.folder == folder)
            };
            if folder.is_empty() {
                list = list.extend(inside().map(|profile| self.saved(profile)));
                continue;
            }
            let closed = self.closed_folders.contains(folder);
            let arrow = if closed { Icon::Right } else { Icon::Down };
            list = list.push(
                button(
                    row![
                        arrow.draw(14.0, ui::MUTED),
                        Icon::Folder.draw(15.0, ui::MUTED),
                        text(folder).size(13).width(Fill),
                        text(inside().count()).size(11).color(ui::MUTED)
                    ]
                    .spacing(6)
                    .align_y(iced::Center),
                )
                .style(ui::quiet)
                .padding([5, 4])
                .width(Fill)
                .on_press(Message::ToggleProfileFolder(folder.to_owned())),
            );
            if !closed {
                let rows = Column::new().spacing(2);
                let rows = rows.extend(inside().map(|profile| self.saved(profile)));
                list = list.push(container(rows).padding(iced::Padding::ZERO.left(12)));
            }
        }
        // Room for the scrollbar, which would cover the buttons.
        container(scrollable(container(list).padding(iced::Padding::ZERO.right(12))))
            .max_height(SAVED_LIST_MAX_HEIGHT)
            .into()
    }

    fn saved(&self, profile: &'a Profile) -> Element<'a, Message> {
        let selected = self.form.profile_id.as_deref();
        let id = profile.id.as_str();
        let kind = match profile.kind() {
            DriverKind::Sqlite => "SQLite",
            DriverKind::DuckDb => "DuckDB",
            DriverKind::Postgres => "PostgreSQL",
            DriverKind::MySql => "MySQL",
            DriverKind::SqlServer => "SQL Server",
            DriverKind::ClickHouse => "ClickHouse",
            DriverKind::Oracle => "Oracle",
            DriverKind::LibSql => "libSQL",
        };
        let open = button(
            column![
                row![
                    text("●").size(12).color(profile.safety.accent()),
                    text(profile.name.as_str()).size(13)
                ]
                .spacing(6),
                text(profile.safety.label()).size(11).color(profile.safety.tint()),
                text(format!("{kind} · {}", profile.detail()))
                    .size(11)
                    .color(ui::MUTED),
            ]
            .spacing(1),
        )
        .style(if selected == Some(id) {
            ui::selected
        } else {
            ui::quiet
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
                    .style(ui::secondary)
                    .on_press(Message::CancelDeleteProfile),
            ]
            .spacing(2)
            .into()
        } else {
            row![
                ui::tool(
                    Icon::Edit,
                    "Edit connection",
                    Message::ProfileEdit(profile.id.clone())
                ),
                ui::tool(
                    Icon::Trash,
                    "Delete connection",
                    Message::DeleteProfile(profile.id.clone())
                ),
            ]
            .into()
        };
        row![open, actions].align_y(iced::Center).into()
    }
}

fn table_tree<'a>(tables: &'a [TableNode], filter: &str, preview: Option<&TableRef>) -> Element<'a, Message> {
    let mut list = Column::new().spacing(1);
    let query = filter.trim().to_lowercase();
    let mut matches = 0;
    for (index, node) in tables.iter().enumerate() {
        let name = node.info.table.display_name();
        if !name.to_lowercase().contains(&query) {
            continue;
        }
        matches += 1;
        let active = preview == Some(&node.info.table);
        let arrow = if node.expanded { Icon::Down } else { Icon::Right };
        let (icon, color) = match node.info.kind {
            TableKind::View => (Icon::View, ui::ORANGE),
            TableKind::Table => (Icon::Table, ui::BLUE),
        };
        let expand = button(arrow.draw(15.0, ui::MUTED))
            .style(ui::quiet)
            .padding([6, 3])
            .on_press(Message::ToggleTable(index));
        let open = button(
            row![icon.draw(16.0, color), text(name).size(13)]
                .spacing(9)
                .align_y(iced::Center),
        )
        .style(if active { ui::selected } else { ui::quiet })
        .padding([6, 6])
        .width(Fill)
        .on_press(Message::OpenTable(index));
        let structure = Message::Structure(structure::Action::Open(node.info.table.clone()));
        let menu = Message::TableMenu(table_menu::Action::Target(node.info.clone()));
        list = list.push(mouse_area(row![expand, open].align_y(iced::Center)).on_right_press(menu));
        if node.expanded {
            let details = column![
                columns_view(&node.columns),
                ui::action(Icon::Columns, "Structure", structure).padding([4, 6]),
            ]
            .spacing(4);
            list = list.push(container(details).padding(Padding {
                top: 0.0,
                right: 0.0,
                bottom: 4.0,
                left: 32.0,
            }));
        }
    }
    if matches == 0 {
        list = list.push(
            text(if tables.is_empty() {
                "No tables or views"
            } else {
                "No matching objects"
            })
            .size(13)
            .color(ui::MUTED),
        );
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
                let marker: Element<'_, Message> = if column.primary_key {
                    Icon::Key.draw(13.0, ui::ORANGE).into()
                } else {
                    space().width(13).into()
                };
                let null = if column.nullable { "" } else { " not null" };
                list.push(
                    row![
                        marker,
                        text(column.name.as_str()).size(12).width(Fill),
                        text(format!("{}{null}", column.data_type.to_lowercase()))
                            .size(11)
                            .color(ui::MUTED),
                    ]
                    .spacing(6)
                    .align_y(iced::Center)
                    .padding([3, 0]),
                )
            })
            .into(),
    }
}

fn panel_button(icon: Icon, label: &str, active: bool, message: Message) -> Element<'_, Message> {
    button(
        row![
            icon.draw(15.0, if active { ui::ACCENT } else { ui::SOFT }),
            text(label).size(13)
        ]
        .spacing(7)
        .align_y(iced::Center),
    )
    .padding([5, 10])
    .width(Fill)
    .style(if active { ui::selected } else { ui::quiet })
    .on_press(message)
    .into()
}
