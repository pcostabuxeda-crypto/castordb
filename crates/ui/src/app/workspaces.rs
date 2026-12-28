//! Keep a live engine and editor state per connection, with one shared history.
use super::*;
use iced::futures::StreamExt;
use iced::widget::column;

pub(super) mod compare;
mod session;
pub(super) use compare::Command;

#[cfg(test)]
mod tests;

type Id = u64;

struct Workspace {
    id: Id,
    app: App,
}

impl Workspace {
    fn dirty(&self) -> bool {
        self.app.tabs.iter().any(|tab| tab.dirty)
    }

    fn busy(&self) -> bool {
        self.app
            .tabs
            .iter()
            .any(|tab| tab.is_busy() || tab.exporting.is_some())
            || self.app.backup.running().is_some()
    }

    fn can_switch(&self) -> bool {
        let app = &self.app;
        app.pending_close.is_none()
            && app.pending_edit.is_none()
            && app.pending_run.is_none()
            && app.prompt.is_none()
            && app.editing.is_none()
            && app.import.is_none()
            && app.palette.is_none()
            && app.snippets.is_none()
            && app.diagram.is_none()
            && !app.files.open
    }
}

pub struct Desktop {
    workspaces: Vec<Workspace>,
    active: usize,
    next_id: Id,
    comparison: Option<compare::Comparison>,
    session: session::Session,
}

#[derive(Clone, Debug)]
pub enum Action {
    System(iced::theme::Mode),
    Session(session::Command),
    Compare(Command),
    Current(Message),
    Scoped(Id, Message),
    New,
    Select(Id),
    Close(Id),
}

impl Desktop {
    pub fn new() -> (Self, Task<Action>) {
        let (app, load) = App::new();
        let mut desktop = Self::from_app(app);
        let restore = desktop.load_session();
        (
            desktop,
            Task::batch([
                restore,
                load.map(|m| Action::Scoped(1, m)),
                iced::system::theme().map(Action::System),
            ]),
        )
    }

    pub(super) fn from_app(app: App) -> Self {
        Self {
            workspaces: vec![Workspace { id: 1, app }],
            active: 0,
            next_id: 2,
            comparison: None,
            session: session::Session::default(),
        }
    }

    fn current(&self) -> &Workspace {
        &self.workspaces[self.active]
    }

    pub(super) fn active_app(&mut self) -> &mut App {
        &mut self.workspaces[self.active].app
    }

    pub fn title(&self) -> String {
        self.current().app.title()
    }

    /// `None` lets the window follow the system: macOS reports no changes to
    /// a window with a fixed theme. `view` applies the colours in every case.
    pub fn theme(&self) -> Option<Theme> {
        (ui::appearance() != ui::Appearance::System).then(ui::theme)
    }

    pub fn style(&self, _: &Theme) -> iced::theme::Style {
        iced::theme::Style {
            background_color: ui::BASE.get(),
            text_color: ui::TEXT.get(),
        }
    }

    pub fn subscription(&self) -> Subscription<Action> {
        // A stable subscription per ID keeps background engines running even when
        // earlier workspaces close. Only the visible workspace receives shortcuts.
        let engines = self.workspaces.iter().map(|workspace| {
            Subscription::run_with(workspace.id, |&id| {
                engine_events().map(move |message| Action::Scoped(id, message))
            })
        });
        Subscription::batch(engines.chain([
            self.current().app.subscription().map(Action::Current),
            self.session.subscription(),
            iced::system::theme_changes().map(Action::System),
            if self.comparison.as_ref().is_some_and(|c| c.running()) {
                iced::time::every(std::time::Duration::from_millis(250))
                    .map(|_| Action::Compare(Command::tick()))
            } else {
                Subscription::none()
            },
        ]))
    }

    // The active App owns the only live history and profile list. Lend them to
    // a background update without cloning SQL, resetting the store's generation
    // counter or letting concurrent queries reuse a history key.
    fn transfer_shared(&mut self, index: usize) {
        if let Ok([current, other]) = self.workspaces.get_disjoint_mut([self.active, index]) {
            let (a, b) = (&mut current.app, &mut other.app);
            std::mem::swap(&mut a.history, &mut b.history);
            std::mem::swap(&mut a.profiles, &mut b.profiles);
            std::mem::swap(&mut a.next_query_id, &mut b.next_query_id);
        }
    }

    fn activate(&mut self, index: usize) -> Task<Action> {
        self.transfer_shared(index);
        self.active = index;
        let workspace = self.current();
        let id = workspace.id;
        workspace
            .app
            .tab()
            .grid
            .restore_scroll()
            .map(move |m| Action::Scoped(id, m))
    }

    fn add(&mut self) -> Task<Action> {
        let mut app = App::empty(None, self.current().app.store.clone(), History::default(), None);
        app.session_enabled = self.current().app.session_enabled;
        self.workspaces.push(Workspace {
            id: self.next_id,
            app,
        });
        self.next_id += 1;
        self.activate(self.workspaces.len() - 1)
    }

    fn route(&mut self, action: Action) -> Task<Action> {
        if self.comparison.is_some() {
            match &action {
                Action::Current(Message::Cancel) => return self.compare(Command::Close),
                Action::Current(Message::CloseWindow(_)) => self.comparison = None,
                Action::Compare(_) | Action::Scoped(..) | Action::Current(Message::Tab { .. }) => {}
                _ => return Task::none(),
            }
        }
        let current = self.current();
        match action {
            Action::Compare(command) => self.compare(command),
            Action::Current(Message::CloseWindow(_)) if current.app.import.is_some() => Task::none(),
            Action::Current(message) => self.deliver(current.id, message),
            Action::Scoped(id, Message::DuckDbMemory)
                if id == current.id
                    && (current.dirty()
                        || !matches!(current.app.connection, ConnectionState::Disconnected)) =>
            {
                if !current.can_switch() {
                    return Task::none();
                }
                let activate = self.add();
                self.active_app().startup = Some(Startup::Local(":memory:".into()));
                activate
            }
            Action::Scoped(id, Message::NewProfile) if id == current.id => {
                if !current.can_switch() {
                    Task::none()
                } else if matches!(current.app.connection, ConnectionState::Disconnected) && !current.dirty()
                {
                    self.deliver(id, Message::NewProfile)
                } else {
                    self.add()
                }
            }
            Action::Scoped(id, message) => self.deliver(id, message),
            Action::New if current.can_switch() => self.add(),
            Action::Select(id) if current.can_switch() => {
                match self.workspaces.iter().position(|w| w.id == id) {
                    Some(index) if index != self.active => self.activate(index),
                    _ => Task::none(),
                }
            }
            Action::Close(id) if id == current.id && self.workspaces.len() > 1 && current.can_switch() => {
                if current.busy() {
                    self.active_app().notice =
                        Some("Wait for queries and exports to finish or cancel them first.".into());
                    return Task::none();
                }
                let task = self.active_app().request_close_all(CloseTarget::Workspace);
                self.finish(task)
            }
            _ => Task::none(),
        }
    }

    fn deliver(&mut self, id: Id, message: Message) -> Task<Action> {
        if let (Some(comparison), Message::Engine(event)) = (&mut self.comparison, &message) {
            if comparison.includes(id) {
                match event {
                    Event::SchemaLoaded { id: request, result } => {
                        if let Some(task) = comparison.receive(id, *request, result.clone()) {
                            return task;
                        }
                    }
                    Event::Copy { id, status } => return self.copy_status(*id, status.clone()),
                    Event::Connected { .. } | Event::Disconnected | Event::ConnectFailed(_) => {
                        self.comparison = None;
                    }
                    _ => {}
                }
            }
        }
        let index = match self.workspaces.iter().position(|w| w.id == id) {
            Some(index) => index,
            // Startup and persistence can outlive the workspace that initiated them.
            None if matches!(
                message,
                Message::ProfilesLoaded(_)
                    | Message::ProfilesSaved(_)
                    | Message::ProfilesPicked(_)
                    | Message::ProfilesExported(_)
                    | Message::HistoryLoaded(_)
                    | Message::HistorySaved(_)
            ) =>
            {
                self.active
            }
            None => return Task::none(),
        };
        if index == self.active {
            let task = self.workspaces[index].app.update(message);
            self.finish(task)
        } else {
            self.transfer_shared(index);
            let task = self.workspaces[index].app.update(message);
            self.transfer_shared(index);
            task.map(move |m| Action::Scoped(id, m))
        }
    }

    fn finish(&mut self, task: Task<Message>) -> Task<Action> {
        let current = &mut self.workspaces[self.active];
        let id = current.id;
        if current.app.pending_close.is_some()
            || current.app.closing.is_none()
            || current.app.in_transaction()
        {
            return task.map(move |m| Action::Scoped(id, m));
        }
        match current.app.closing.take() {
            Some(CloseTarget::Workspace) => {
                if self.workspaces.len() <= 1 {
                    return Task::none();
                }
                let old = self.active;
                let next = if old == 0 { 1 } else { old - 1 };
                let restore = self.activate(next);
                // Dropping the handle shuts down just this engine and its cursors.
                self.workspaces.remove(old);
                self.active = next.min(old);
                restore
            }
            Some(CloseTarget::Window(window)) => {
                if let Some(index) = self
                    .workspaces
                    .iter()
                    .position(|workspace| workspace.dirty() || workspace.app.in_transaction())
                {
                    let _ = self.activate(index);
                    let workspace = &mut self.workspaces[index];
                    let id = workspace.id;
                    workspace
                        .app
                        .request_close_all(CloseTarget::Window(window))
                        .map(move |m| Action::Scoped(id, m))
                } else {
                    self.finish_session(window)
                }
            }
            None => Task::none(),
        }
    }

    pub fn view(&self) -> Element<'_, Action> {
        iced::widget::themer(Some(ui::theme()), self.body()).into()
    }

    fn body(&self) -> Element<'_, Action> {
        if let Some(view) = self.session.view() {
            return view;
        }
        if let Some(comparison) = &self.comparison {
            return comparison.view(self.sources());
        }
        let workspace = self.current();
        let id = workspace.id;
        let body = workspace.app.view().map(move |m| Action::Scoped(id, m));
        if self.workspaces.len() == 1 {
            return body;
        }
        let enabled = workspace.can_switch();
        let mut tabs = Row::new().spacing(6).align_y(iced::Center);
        for item in &self.workspaces {
            let active = item.id == id;
            let (label, color) = match &item.app.connection {
                ConnectionState::Connected { label, .. } => (label.as_str(), item.app.safety.accent()),
                ConnectionState::Connecting => ("Connecting…", ui::ORANGE.get()),
                ConnectionState::Disconnected => ("Disconnected", ui::MUTED.get()),
            };
            let status = if item.busy() {
                "  Running…"
            } else if item.app.in_transaction() {
                "  Transaction"
            } else if item.dirty() {
                "  •"
            } else {
                ""
            };
            let label = if matches!(item.app.connection, ConnectionState::Connected { .. }) {
                format!("{}   {label}  ·  {}{status}", item.id, item.app.safety.label())
            } else {
                format!("{}   {label}{status}", item.id)
            };
            let select = button(
                row![Icon::Database.draw(15.0, color), text(label).size(13)]
                    .spacing(8)
                    .align_y(iced::Center),
            )
            .style(if active { ui::selected } else { ui::quiet })
            .padding([6, 10])
            .on_press_maybe(enabled.then_some(Action::Select(item.id)));
            tabs = tabs.push(select);
            if active {
                tabs = tabs.push(
                    button(Icon::Close.draw(15.0, ui::SOFT))
                        .style(ui::quiet)
                        .padding(5)
                        .on_press_maybe(enabled.then_some(Action::Close(id))),
                );
            }
        }
        let strip = scrollable(tabs)
            .width(Fill)
            .direction(Direction::Horizontal(Scrollbar::new().width(3).scroller_width(3)));
        let add = button(
            row![Icon::Plus.draw(15.0, ui::ACCENT), text("New connection").size(13)]
                .spacing(6)
                .align_y(iced::Center),
        )
        .style(ui::secondary)
        .padding([6, 10])
        .on_press_maybe(enabled.then_some(Action::New));
        let compare = button(
            row![
                Icon::Columns.draw(15.0, ui::SOFT),
                text("Compare or copy").size(13)
            ]
            .spacing(6)
            .align_y(iced::Center),
        )
        .style(ui::secondary)
        .padding([6, 10])
        .on_press_maybe((enabled && self.sources().len() >= 2).then_some(Action::Compare(Command::Open)));
        let header = container(
            row![ui::heading("WORKSPACES"), strip, compare, add]
                .align_y(iced::Center)
                .spacing(14),
        )
        .padding([6, 14])
        .width(Fill)
        .style(ui::surface(ui::BASE));
        column![header, ui::divider().map(Action::Current), body].into()
    }
}
