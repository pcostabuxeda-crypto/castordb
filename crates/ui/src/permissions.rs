//! Full-window list of the users and roles of the server, and what each one can
//! do on every table. It changes nothing.
use crate::app::Message;
use crate::design::{self as ui, Icon};
use castordb_core::permissions::{Access, Account, Accounts, Reach};
use castordb_core::DriverKind;
use iced::keyboard::{self, key::Named, Key};
use iced::widget::{button, column, container, responsive, row, scrollable, space, text, text_input, Column};
use iced::{event, window, Center, Element, Fill, Font};

/// A longer list is slow to draw. The filters reach the rest.
const SHOWN: usize = 200;
const LIST_WIDTH: f32 = 290.0;
const NAME_WIDTH: f32 = 170.0;
const ACTION_WIDTH: f32 = 78.0;

#[derive(Clone, Debug)]
pub enum Action {
    Open,
    Close,
    Refresh,
    Pick(String),
    FindAccount(String),
    FindTable(String),
}

fn msg(action: Action) -> Message {
    Message::Permissions(action)
}

pub use castordb_core::permissions::available;

/// Works while a filter has the focus too, and leaves out the other shortcuts.
pub fn navigation(event: iced::Event, _: event::Status, _: window::Id) -> Option<Message> {
    let iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) = event else {
        return None;
    };
    match key.as_ref() {
        Key::Named(Named::Escape) => Some(msg(Action::Close)),
        Key::Named(Named::Tab) if !modifiers.command() && !modifiers.alt() => Some(Message::Tab {
            backwards: modifiers.shift(),
        }),
        _ => None,
    }
}

pub struct View {
    pub id: u64,
    kind: DriverKind,
    accounts: Option<Result<Accounts, String>>,
    chosen: Option<String>,
    access: Option<Result<Access, String>>,
    account_filter: String,
    table_filter: String,
}

impl View {
    pub fn loading(id: u64, kind: DriverKind) -> Self {
        Self {
            id,
            kind,
            accounts: None,
            chosen: None,
            access: None,
            account_filter: String::new(),
            table_filter: String::new(),
        }
    }

    /// Reads the list again under a new `id`, which leaves out late answers.
    pub fn reload(&mut self, id: u64) {
        self.id = id;
        self.accounts = None;
        self.access = None;
    }

    /// Returns the account to show: the one from before, or the user's own.
    pub fn loaded(&mut self, result: Result<Accounts, String>) -> Option<String> {
        let found = result.as_ref().ok().and_then(|accounts| {
            let list = &accounts.list;
            let named = |account: &&Account| Some(&account.name) == self.chosen.as_ref();
            let own = || list.iter().find(|account| account.current);
            list.iter().find(named).or_else(own).or(list.first())
        });
        let name = found.map(|account| account.name.clone());
        self.accounts = Some(result);
        self.chosen = None;
        name
    }

    pub fn pick(&mut self, name: String) {
        self.chosen = Some(name);
        self.access = None;
    }

    pub fn access_loaded(&mut self, name: &str, result: Result<Access, String>) {
        if self.chosen.as_deref() == Some(name) {
            self.access = Some(result);
        }
    }

    pub fn find_account(&mut self, filter: String) {
        self.account_filter = filter;
    }

    pub fn find_table(&mut self, filter: String) {
        self.table_filter = filter;
    }

    pub fn view(&self) -> Element<'_, Message> {
        let bar = row![
            Icon::Key.draw(20.0, ui::ACCENT),
            text("Users and permissions").font(ui::BOLD).size(17),
            space().width(Fill),
            ui::action(Icon::Refresh, "Refresh", msg(Action::Refresh)).style(ui::secondary),
            ui::action(Icon::Close, "Close", msg(Action::Close)),
        ]
        .align_y(Center)
        .spacing(10);
        let mut page = column![
            container(bar)
                .padding([12, 16])
                .style(ui::surface(ui::PANEL))
                .width(Fill),
            ui::divider(),
        ];
        let body: Element<'_, Message> = match &self.accounts {
            None => note("Asking the server…"),
            Some(Err(error)) => note(error),
            Some(Ok(accounts)) => {
                if let Some(hidden) = accounts.hidden {
                    page = page.push(
                        container(text(hidden).size(13).color(ui::ORANGE))
                            .padding([10, 16])
                            .width(Fill),
                    );
                    page = page.push(ui::divider());
                }
                row![
                    container(self.accounts(&accounts.list))
                        .width(LIST_WIDTH)
                        .height(Fill)
                        .style(ui::surface(ui::PANEL)),
                    self.account(&accounts.list),
                ]
                .into()
            }
        };
        page.push(container(body).height(Fill))
            .push(ui::divider())
            .push(container(text(footer(self.kind)).size(12).color(ui::MUTED)).padding([9, 16]))
            .height(Fill)
            .into()
    }

    fn accounts<'a>(&'a self, list: &'a [Account]) -> Element<'a, Message> {
        let filter = self.account_filter.trim().to_lowercase();
        let found: Vec<_> = list
            .iter()
            .filter(|account| account.name.to_lowercase().contains(&filter))
            .collect();
        let mut names = Column::new().spacing(1);
        for account in found.iter().take(SHOWN) {
            let chosen = self.chosen.as_ref() == Some(&account.name);
            let mut line = row![text(&account.name).size(13).width(Fill).wrapping(WRAP)]
                .spacing(8)
                .align_y(Center);
            if account.current {
                line = line.push(text("you").size(11).color(ui::ACCENT));
            }
            if account.role {
                line = line.push(text("role").size(11).color(ui::MUTED));
            }
            names = names.push(
                button(line)
                    .style(if chosen { ui::selected } else { ui::quiet })
                    .padding([6, 8])
                    .width(Fill)
                    .on_press(msg(Action::Pick(account.name.clone()))),
            );
        }
        if let Some(label) = left_out(found.len(), "accounts") {
            names = names.push(label);
        }
        column![
            filter_input(
                "Filter users and roles",
                &self.account_filter,
                Action::FindAccount
            ),
            scrollable(container(names).padding(iced::Padding::ZERO.right(12))).height(Fill),
        ]
        .spacing(10)
        .padding(12)
        .into()
    }

    /// The right side: the chosen account and its table.
    fn account<'a>(&'a self, list: &'a [Account]) -> Element<'a, Message> {
        let chosen = self.chosen.as_ref();
        let Some(account) = list.iter().find(|account| Some(&account.name) == chosen) else {
            return note("The server lists no users.");
        };
        let mut about = Vec::new();
        if !account.note.is_empty() {
            about.push(account.note.clone());
        }
        about.push(match account.member_of.as_slice() {
            [] => "no roles".to_owned(),
            roles => format!("roles: {}", roles.join(", ")),
        });
        let head = row![
            column![
                text(&account.name).font(ui::BOLD).size(16).wrapping(WRAP),
                text(about.join("  ·  ")).size(12).color(ui::SOFT).wrapping(WRAP),
            ]
            .spacing(4)
            .width(Fill),
            container(filter_input(
                "Filter tables",
                &self.table_filter,
                Action::FindTable
            ))
            .width(220),
        ]
        .spacing(16)
        .align_y(Center);
        let body: Element<'_, Message> = match &self.access {
            None => note("Reading its permissions…"),
            Some(Err(error)) => note(error),
            Some(Ok(access)) if access.tables.is_empty() => note("There are no tables here."),
            Some(Ok(access)) => self.tables(access),
        };
        column![head, body]
            .spacing(14)
            .padding(16)
            .width(Fill)
            .height(Fill)
            .into()
    }

    fn tables<'a>(&'a self, access: &'a Access) -> Element<'a, Message> {
        let needed = NAME_WIDTH + ACTION_WIDTH * access.actions.len() as f32 + 24.0;
        responsive(move |size| {
            let cell = |label, color: ui::Tone| {
                container(text(label).size(11).color(color).align_x(Center)).center_x(ACTION_WIDTH)
            };
            let mut head = row![text("Table").size(12).color(ui::SOFT).width(Fill)].align_y(Center);
            for action in access.actions {
                head = head.push(
                    container(text(*action).size(11).color(ui::SOFT).align_x(Center)).center_x(ACTION_WIDTH),
                );
            }
            let filter = self.table_filter.trim().to_lowercase();
            let found: Vec<_> = access
                .tables
                .iter()
                .map(|(table, reaches)| (table.display_name(), reaches))
                .filter(|(name, _)| name.to_lowercase().contains(&filter))
                .collect();
            let count = found.len();
            let mut lines = Column::new();
            for (name, reaches) in found.into_iter().take(SHOWN) {
                let name = text(name).size(13).font(Font::MONOSPACE).wrapping(WRAP);
                let mut line = row![container(name).width(Fill)].align_y(Center);
                for reach in reaches {
                    line = line.push(match reach {
                        Reach::Everything => cell("yes", ui::ACCENT),
                        Reach::SomeColumns => cell("some columns", ui::ORANGE),
                        Reach::Nothing => cell("–", ui::MUTED),
                    });
                }
                lines = lines.push(container(line).padding([7, 12])).push(ui::divider());
            }
            if count == 0 {
                lines =
                    lines.push(container(text("No matching tables").size(12).color(ui::MUTED)).padding(12));
            }
            if let Some(label) = left_out(count, "tables") {
                lines = lines.push(label);
            }
            let table = column![
                container(head).padding([9, 12]).style(ui::surface(ui::PANEL)),
                ui::divider(),
                scrollable(lines).width(Fill).height(Fill),
            ]
            .width(size.width.max(needed))
            .height(Fill);
            scrollable(table)
                .direction(scrollable::Direction::Horizontal(
                    // Its own place, not over the last row.
                    scrollable::Scrollbar::new().spacing(4),
                ))
                .width(Fill)
                .height(Fill)
                .into()
        })
        .into()
    }
}

const WRAP: text::Wrapping = text::Wrapping::WordOrGlyph;

fn note(label: &str) -> Element<'_, Message> {
    container(text(label).color(ui::SOFT).wrapping(WRAP))
        .center(Fill)
        .padding(24)
        .into()
}

fn filter_input<'a>(hint: &str, value: &str, action: fn(String) -> Action) -> Element<'a, Message> {
    text_input(hint, value)
        .style(ui::input)
        .size(13)
        .padding(8)
        .on_input(move |value| msg(action(value)))
        .into()
}

fn left_out(count: usize, what: &str) -> Option<Element<'static, Message>> {
    (count > SHOWN).then(|| {
        let label = format!("The first {SHOWN} of {count} {what}. Filter to see others.");
        container(text(label).size(12).color(ui::MUTED))
            .padding(12)
            .into()
    })
}

fn footer(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::Postgres => {
            "What each one can do by itself and through its roles. Superusers can do everything. \
             This view changes nothing."
        }
        DriverKind::SqlServer => {
            "What each one can do in this database, by itself and through its roles. Permissions given on the \
             whole server are only counted for sysadmin. This view changes nothing."
        }
        _ => {
            "What each one can do by itself and through its roles, also those that it must turn on with SET ROLE. \
             This view changes nothing."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(name: &str, current: bool) -> Account {
        Account {
            name: name.into(),
            role: false,
            note: String::new(),
            member_of: Vec::new(),
            current,
        }
    }

    #[test]
    fn it_starts_with_the_user_and_keeps_the_choice() {
        let mut view = View::loading(1, DriverKind::Postgres);
        let accounts = |names: &[&str]| {
            Ok(Accounts {
                list: names.iter().map(|name| account(name, *name == "me")).collect(),
                hidden: None,
            })
        };
        assert_eq!(view.loaded(accounts(&["ana", "me"])).as_deref(), Some("me"));
        view.pick("ana".into());
        let access = |name: &str, view: &mut View| {
            view.access_loaded(name, Err(name.into()));
            view.access.is_some()
        };
        assert!(!access("me", &mut view), "a late answer about another account");
        assert!(access("ana", &mut view));
        view.reload(2);
        assert_eq!(view.loaded(accounts(&["ana", "me"])).as_deref(), Some("ana"));
        view.pick("ana".into());
        assert_eq!(view.loaded(accounts(&["bob", "me"])).as_deref(), Some("me"));
        assert_eq!(view.loaded(accounts(&[])), None);
        assert_eq!(view.loaded(Err("no".into())), None);
    }
}
