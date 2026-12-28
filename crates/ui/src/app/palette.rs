//! Search local workspace metadata. Only explicit activation dispatches an action.
#[cfg(test)]
mod tests;

use super::{App, ConnectionState, Message};
use crate::design::{self as ui, Icon};
use castordb_core::{TableKind, TableRef};
use iced::keyboard::{self, key::Named, Key};
use iced::widget::{
    button, column, container, mouse_area, opaque, operation::focus, row, space, text, text_input,
};
use iced::{event, mouse, window, Center, Element, Fill, Task};

const PAGE: usize = 7;
const INPUT: &str = "command-search";
const SHORTCUT: &str = if cfg!(target_os = "macos") {
    "Cmd+Shift+P"
} else {
    "Ctrl+Shift+P"
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    All,
    Commands,
    Objects,
    Tabs,
}

#[derive(Clone, Debug)]
pub enum Action {
    Open(Scope),
    Search(String),
    Scope(Scope),
    Move(isize),
    Pick(usize),
    Accept,
    Close,
}

fn msg(action: Action) -> Message {
    Message::Palette(action)
}

pub fn shortcut(key: &Key, modifiers: keyboard::Modifiers) -> Option<Message> {
    if modifiers.command()
        && !modifiers.alt()
        && matches!(key.as_ref(), Key::Character(c) if c.eq_ignore_ascii_case("p"))
    {
        Some(msg(Action::Open(if modifiers.shift() {
            Scope::All
        } else {
            Scope::Objects
        })))
    } else {
        None
    }
}

// Listen even when the input captures Escape to release focus.
pub(super) fn navigation(event: iced::Event, _: event::Status, _: window::Id) -> Option<Message> {
    let iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) = event else {
        return None;
    };
    Some(msg(match key.as_ref() {
        Key::Named(Named::Escape) => Action::Close,
        Key::Named(Named::ArrowDown) => Action::Move(1),
        Key::Named(Named::ArrowUp) => Action::Move(-1),
        Key::Named(Named::Enter) if !modifiers.command() && !modifiers.alt() => Action::Accept,
        _ => return None,
    }))
}

pub(super) fn launcher() -> Element<'static, Message> {
    button(
        row![
            Icon::Search.draw(15.0, ui::SOFT),
            text("Commands").size(12),
            text(SHORTCUT).size(11).color(ui::MUTED)
        ]
        .align_y(Center)
        .spacing(8),
    )
    .padding([6, 10])
    .style(ui::secondary)
    .on_press(msg(Action::Open(Scope::All)))
    .into()
}

enum Target {
    Command(Box<Message>),
    Object(TableRef),
    Tab(u32),
}

struct Entry {
    label: String,
    search: String,
    icon: Icon,
    hint: String,
    target: Target,
}

impl Entry {
    fn scope(&self) -> Scope {
        match self.target {
            Target::Command(_) => Scope::Commands,
            Target::Tab(_) => Scope::Tabs,
            Target::Object(_) => Scope::Objects,
        }
    }

    fn new(label: String, icon: Icon, hint: String, target: Target) -> Self {
        let search = label.to_lowercase();
        Self {
            label,
            search,
            icon,
            hint,
            target,
        }
    }
}

pub(super) struct Palette {
    entries: Vec<Entry>,
    scope: Scope,
    query: String,
    matches: Vec<usize>,
    selected: usize,
}

// Prefer exact names, prefixes and substrings over subsequences ("ordit").
fn score(name: &str, query: &str) -> Option<usize> {
    if query.is_empty() || name == query {
        return Some(0);
    }
    if name.starts_with(query) {
        return Some(1);
    }
    if name.contains(query) {
        return Some(2);
    }
    let mut chars = name.chars();
    query.chars().all(|c| chars.any(|x| x == c)).then_some(3)
}

impl Palette {
    fn new(app: &App, scope: Scope) -> Self {
        let mut entries = Vec::new();
        let mut command = |label: &str, icon, hint: &str, action| {
            let hint = if cfg!(target_os = "macos") {
                hint.replace("Ctrl", "Cmd")
            } else {
                hint.to_owned()
            };
            entries.push(Entry::new(
                label.into(),
                icon,
                hint,
                Target::Command(Box::new(action)),
            ));
        };
        let connected = matches!(app.connection, ConnectionState::Connected { .. });
        command("New query tab", Icon::Plus, "Ctrl+T", Message::NewTab);
        command("Open SQL file", Icon::Folder, "Ctrl+O", Message::OpenSqlFile);
        command(
            "SQL snippets",
            Icon::Code,
            "Ctrl+Shift+K",
            super::snippets::open(),
        );
        if !app.home && app.tab().chart.is_none() {
            command(
                "Save as SQL snippet",
                Icon::Plus,
                "Selection or query",
                Message::Snippets(super::snippets::Action::FromEditor),
            );
        }
        if !connected {
            command(
                "Start DuckDB in memory",
                Icon::Database,
                "Temporary",
                Message::DuckDbMemory,
            );
        }
        if super::data_files::available(&app.connection, app.safety.read_only) {
            command(
                "Explore data files",
                Icon::Folder,
                "DuckDB",
                Message::DataFiles(super::data_files::Action::Open),
            );
        }
        if connected {
            command(
                "Show schema diagram",
                Icon::Diagram,
                "Explorer",
                Message::Diagram(crate::diagram::Action::Open),
            );
        }
        if connected {
            command(
                "Find a value in every table",
                Icon::Search,
                "Explorer",
                Message::ValueSearch(crate::value_search::Action::Open),
            );
            command(
                "Show table sizes and unused indexes",
                Icon::Chart,
                "Explorer",
                Message::Sizes(crate::sizes::Action::Open),
            );
            if !app.safety.read_only {
                command(
                    "Create a table",
                    Icon::Plus,
                    "Explorer",
                    Message::Designer(crate::designer::Action::Create),
                );
            }
            command(
                "Back up tables to a SQL file",
                Icon::Download,
                "Explorer",
                Message::Backup(crate::backup::Action::Open),
            );
        }
        if matches!(app.connection, ConnectionState::Connected { kind, .. } if crate::activity::available(kind))
        {
            command(
                "Show active queries",
                Icon::Clock,
                "Server",
                Message::Activity(crate::activity::Action::Open),
            );
        }
        if matches!(app.connection, ConnectionState::Connected { kind, .. } if crate::permissions::available(kind))
        {
            command(
                "Show users and permissions",
                Icon::Key,
                "Server",
                Message::Permissions(crate::permissions::Action::Open),
            );
        }
        use super::transaction::Action as Transaction;
        if app.can_begin() {
            command(
                "Begin transaction",
                Icon::Commit,
                "Commit by hand",
                Message::Transaction(Transaction::Begin),
            );
        }
        if app.in_transaction() {
            command(
                "Commit transaction",
                Icon::Commit,
                "Save changes",
                Message::Transaction(Transaction::Commit),
            );
            command(
                "Roll back transaction",
                Icon::Commit,
                "Undo changes",
                Message::Transaction(Transaction::RollBack),
            );
        }
        let tab = app.tab();
        if !app.home {
            if tab.chart.is_some() {
                command(
                    "Return to result table",
                    Icon::Table,
                    "Esc",
                    Message::Chart(crate::chart::Action::Close),
                );
            } else if tab.plan.is_some() {
                command(
                    "Close query plan",
                    Icon::Close,
                    "Esc",
                    Message::Plan(crate::plan::Action::Close),
                );
            } else {
                if connected && !tab.is_busy() && tab.exporting.is_none() {
                    command(
                        "Explain query plan",
                        Icon::Diagram,
                        "SQL",
                        Message::Plan(crate::plan::Action::Open),
                    );
                }
                if let Some(table) = tab.preview_of.as_ref().filter(|_| connected) {
                    command(
                        "Show table structure",
                        Icon::Columns,
                        &table.display_name(),
                        Message::Structure(crate::structure::Action::Open(table.clone())),
                    );
                }
                if tab.grid.visible_count() > 0 && !tab.is_busy() {
                    command(
                        "Chart query results",
                        Icon::Chart,
                        "Results",
                        Message::Chart(crate::chart::Action::Open),
                    );
                }
                if !tab.filters.columns.is_empty() {
                    command(
                        "Search and filter results",
                        Icon::Filter,
                        "Ctrl+F",
                        Message::Filter(crate::filters::Action::Open),
                    );
                }
                for (action, label, keys) in crate::editor::LineAction::COMMANDS {
                    let hint = if cfg!(target_os = "macos") {
                        keys.replace("Alt", "Option")
                    } else {
                        keys.to_owned()
                    };
                    command(label, Icon::Code, &hint, Message::Lines(action));
                }
                command(
                    "Format SQL",
                    Icon::Format,
                    crate::formatting::SHORTCUT,
                    Message::Format(crate::formatting::Action::Run),
                );
                command(
                    "Find and replace",
                    Icon::Search,
                    crate::find::SHORTCUT,
                    Message::Find(crate::find::Action::Open),
                );
                command(
                    if app.editor_expanded {
                        "Show results"
                    } else {
                        "Expand SQL editor"
                    },
                    Icon::Expand,
                    "Ctrl+J",
                    Message::ToggleEditor,
                );
            }
        }
        command(
            "Show query history",
            Icon::Clock,
            "Sidebar",
            Message::ShowHistory(true),
        );
        command(
            "Show explorer",
            Icon::Database,
            "Sidebar",
            Message::ShowHistory(false),
        );
        command("Toggle sidebar", Icon::Panel, "Ctrl+B", Message::ToggleSidebar);
        if let Some(enabled) = app.session_enabled {
            command(
                if enabled {
                    "Disable session restore"
                } else {
                    "Enable session restore"
                },
                Icon::Clock,
                if enabled {
                    "Delete recovery copy"
                } else {
                    "Encrypted SQL drafts"
                },
                Message::SetSession(!enabled),
            );
        }
        for (appearance, title, detail) in [
            (ui::Appearance::Dark, "Use dark theme", "Appearance"),
            (ui::Appearance::Light, "Use light theme", "Appearance"),
            (ui::Appearance::System, "Match system theme", "Light or dark"),
        ] {
            if appearance != ui::appearance() {
                command(title, Icon::Settings, detail, Message::SetTheme(appearance));
            }
        }
        command("Zoom in", Icon::Settings, "Ctrl++", Message::Zoom(ui::Zoom::In));
        command("Zoom out", Icon::Settings, "Ctrl+-", Message::Zoom(ui::Zoom::Out));
        command(
            "Reset zoom",
            Icon::Settings,
            "Ctrl+0",
            Message::Zoom(ui::Zoom::Reset),
        );
        match app.renderer {
            crate::rendering::Renderer::Software => command(
                "Use GPU rendering",
                Icon::Settings,
                "Smoother on large screens · restart",
                Message::SetRenderer(crate::rendering::Renderer::Gpu),
            ),
            crate::rendering::Renderer::Gpu => command(
                "Use software rendering",
                Icon::Settings,
                "Less memory · restart",
                Message::SetRenderer(crate::rendering::Renderer::Software),
            ),
        }
        command(
            "Import connections",
            Icon::Upload,
            "Connections",
            Message::ImportProfiles,
        );
        if !app.profiles.is_empty() {
            command(
                "Export connections",
                Icon::Download,
                "Connections",
                Message::ExportProfiles,
            );
        }
        if connected {
            command(
                "Refresh tables and views",
                Icon::Refresh,
                "Explorer",
                Message::RefreshTables,
            );
        }
        if connected && !app.safety.read_only {
            command(
                "Import file",
                Icon::Upload,
                "Database",
                Message::Import(crate::import_wizard::ImportAction::Open),
            );
        }
        if !app.home {
            command("Go to home", Icon::Home, "Workspace", Message::Home);
        }
        for t in &app.tabs {
            let hint = if t.dirty {
                format!("Tab {}  ·  Unsaved", t.number)
            } else {
                format!("Tab {}", t.number)
            };
            entries.push(Entry::new(
                t.title.clone(),
                Icon::Code,
                hint,
                Target::Tab(t.number),
            ));
        }
        if connected {
            for node in &app.tables {
                let (icon, hint) = match node.info.kind {
                    TableKind::Table => (Icon::Table, "Table"),
                    TableKind::View => (Icon::View, "View"),
                };
                let table = &node.info.table;
                entries.push(Entry::new(
                    table.display_name(),
                    icon,
                    hint.into(),
                    Target::Object(table.clone()),
                ));
            }
        }
        let mut palette = Self {
            entries,
            scope,
            query: String::new(),
            matches: vec![],
            selected: 0,
        };
        palette.filter();
        palette
    }

    fn filter(&mut self) {
        self.selected = 0;
        let needle = self.query.trim().to_lowercase();
        self.matches.clear();
        let mut groups: [Vec<usize>; 4] = Default::default();
        for (i, entry) in self.entries.iter().enumerate() {
            if self.scope != Scope::All && self.scope != entry.scope() {
                continue;
            }
            if let Some(rank) = score(&entry.search, &needle) {
                groups[rank].push(i);
            }
        }
        self.matches.extend(groups.into_iter().flatten());
    }

    fn step(&mut self, by: isize) {
        if !self.matches.is_empty() {
            self.selected = (self.selected as isize + by).rem_euclid(self.matches.len() as isize) as usize;
        }
    }

    pub(super) fn view(&self) -> Element<'_, Message> {
        let input = text_input("Find a command, table, view or tab…", &self.query)
            .id(INPUT)
            .on_input(|s| msg(Action::Search(s)))
            .style(ui::input)
            .size(16)
            .padding(11);
        let mut tabs = row![].spacing(5).align_y(Center);
        for (scope, name) in [
            (Scope::All, "All"),
            (Scope::Commands, "Commands"),
            (Scope::Objects, "Tables & views"),
            (Scope::Tabs, "Open tabs"),
        ] {
            tabs = tabs.push(
                button(text(name).size(13))
                    .padding([5, 10])
                    .style(if scope == self.scope {
                        ui::selected
                    } else {
                        ui::quiet
                    })
                    .on_press(msg(Action::Scope(scope))),
            );
        }
        let count = self.matches.len();
        let cursor = if count == 0 { 0 } else { self.selected + 1 };
        tabs = tabs
            .push(space().width(Fill))
            .push(text(format!("{cursor} / {count}")).size(12).color(ui::MUTED));
        let mut list = column![].spacing(2);
        let start = self
            .selected
            .saturating_sub(PAGE / 2)
            .min(count.saturating_sub(PAGE));
        for (pos, &index) in self.matches.iter().enumerate().skip(start).take(PAGE) {
            let item = &self.entries[index];
            let active = self.selected == pos;
            let color = match item.scope() {
                Scope::Objects => ui::BLUE,
                Scope::Tabs => ui::ORANGE,
                _ => ui::ACCENT,
            };
            let line = row![
                item.icon.draw(16.0, color),
                text(&item.label)
                    .size(14)
                    .width(Fill)
                    .wrapping(text::Wrapping::None),
                text(&item.hint)
                    .size(12)
                    .color(if active { ui::ACCENT } else { ui::MUTED }),
            ]
            .align_y(Center)
            .spacing(12);
            list = list.push(
                button(line)
                    .width(Fill)
                    .padding([9, 12])
                    .style(if active { ui::selected } else { ui::quiet })
                    .on_press(msg(Action::Pick(pos))),
            );
        }
        if count == 0 {
            let hint = if self.scope == Scope::Objects
                && !self.entries.iter().any(|e| e.scope() == Scope::Objects)
            {
                "No tables or views available in this workspace."
            } else {
                "No matches. Try a shorter search or choose All."
            };
            list = list.push(
                container(text(hint).size(14).color(ui::MUTED))
                    .center_x(Fill)
                    .padding(22),
            );
        }
        let footer = row![
            text("↑ ↓  Navigate      Enter  Open      Esc  Close")
                .size(12)
                .color(ui::MUTED),
            space().width(Fill),
            text(SHORTCUT).size(12).color(ui::MUTED)
        ]
        .align_y(Center);
        let panel = container(
            column![
                row![
                    Icon::Search.draw(18.0, ui::ACCENT),
                    input,
                    ui::tool(Icon::Close, "Close", msg(Action::Close))
                ]
                .align_y(Center)
                .spacing(10),
                tabs,
                ui::divider(),
                list,
                ui::divider(),
                footer
            ]
            .spacing(9),
        )
        .width(Fill)
        .max_width(650)
        .padding(15)
        .style(ui::frame(ui::PANEL, ui::LINE));
        let overlay = container(opaque(panel))
            .padding([55, 24])
            .center_x(Fill)
            .height(Fill)
            .style(ui::surface(iced::Color::BLACK.scale_alpha(0.52)));
        opaque(
            mouse_area(overlay)
                .on_press(msg(Action::Close))
                .on_scroll(|delta| {
                    let y = match delta {
                        mouse::ScrollDelta::Lines { y, .. } | mouse::ScrollDelta::Pixels { y, .. } => y,
                    };
                    msg(Action::Move(if y > 0.0 {
                        -1
                    } else if y < 0.0 {
                        1
                    } else {
                        0
                    }))
                }),
        )
    }
}

impl App {
    pub(super) fn palette_action(&mut self, action: Action) -> Task<Message> {
        if let Action::Open(scope) = action {
            if self.import.is_some()
                || self.pending_close.is_some()
                || (self.pending_edit.is_some() && self.pending_edit == self.tab().query)
                || self.pending_delete.is_some()
            {
                return Task::none();
            }
            self.palette = Some(Palette::new(self, scope));
            return focus(INPUT);
        }
        match (&mut self.palette, action) {
            (Some(palette), Action::Search(query)) => {
                palette.query = query;
                palette.filter();
            }
            (Some(palette), Action::Scope(scope)) => {
                palette.scope = scope;
                palette.filter();
                return focus(INPUT);
            }
            (Some(palette), Action::Move(by)) => palette.step(by),
            (Some(_), Action::Close) => {
                self.palette = None;
                if !self.home && self.tab().chart.is_none() {
                    return focus("sql-editor");
                }
            }
            (Some(palette), action @ (Action::Accept | Action::Pick(_))) => {
                let pos = if let Action::Pick(pos) = action {
                    pos
                } else {
                    palette.selected
                };
                let Some(&index) = palette.matches.get(pos) else {
                    return Task::none();
                };
                let entry = palette.entries.swap_remove(index);
                self.palette = None;
                match entry.target {
                    Target::Command(message) => {
                        if matches!(*message, Message::ShowHistory(_)) {
                            self.sidebar_open = true;
                        }
                        return self.update(*message);
                    }
                    Target::Tab(number) => {
                        if let Some(index) = self.tab_index(number) {
                            return Task::batch([self.select_tab(index), focus("sql-editor")]);
                        }
                    }
                    Target::Object(table) => {
                        // The engine may have refreshed or reordered the catalog during the search.
                        if let Some(index) = self.tables.iter().position(|node| node.info.table == table) {
                            return self.open_table(index);
                        }
                        self.notice = Some("This table or view is no longer available.".into());
                    }
                }
            }
            _ => {}
        }
        Task::none()
    }
}
