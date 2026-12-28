//! The open transaction of a connection: begin, commit and roll back.
use castordb_core::engine::Request;
use castordb_core::transaction::{supported, Status};
use castordb_core::DriverKind;
use iced::widget::{button, column, container, row, text};
use iced::{Center, Element, Fill, Task, Theme};

use super::{App, ConnectionState, Message};
use crate::design::{self as ui, Icon};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Begin,
    Commit,
    /// Also closes a transaction that ended by itself.
    RollBack,
    /// Do not leave the connection after all.
    Stay,
}

fn msg(action: Action) -> Message {
    Message::Transaction(action)
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Opening,
    Open,
    Committing,
    RollingBack,
    /// It ended by itself; the user has not closed it yet.
    Over,
}

pub(super) struct Transaction {
    state: State,
    /// What happened to it, if anything did.
    note: Option<String>,
}

impl App {
    pub(super) fn can_begin(&self) -> bool {
        matches!(self.connection, ConnectionState::Connected { kind, .. } if supported(kind))
            && !self.safety.read_only
            && self.transaction.is_none()
    }

    /// Whether leaving the connection now would lose changes.
    pub(super) fn in_transaction(&self) -> bool {
        self.transaction
            .as_ref()
            .is_some_and(|transaction| transaction.state != State::Over)
    }

    /// Messages that replace the connection wait for the user to end the
    /// transaction. Closing a workspace or the window waits with `closing`.
    pub(super) fn leaves_transaction(&self, message: &Message) -> bool {
        let leaves = match message {
            Message::Disconnect
            | Message::Connect
            | Message::OpenSample
            | Message::ProfileConnect(_)
            | Message::FilePicked(Some(_)) => true,
            Message::FileDropped(path) => {
                !super::is_sql_file(path)
                    && !crate::import_wizard::is_import_file(path)
                    && super::data_reader(path).is_none()
            }
            _ => false,
        };
        leaves && self.in_transaction()
    }

    /// For the actions that write on another connection, which would wait for
    /// the transaction. Tells the user and returns true if it is open.
    pub(super) fn blocked_by_transaction(&mut self) -> bool {
        let blocked = self.transaction.is_some();
        if blocked {
            self.notice = Some("Commit or roll back the open transaction first.".into());
        }
        blocked
    }

    pub(super) fn transaction_action(&mut self, action: Action) {
        let (request, state) = match action {
            Action::Begin => {
                // One that is running would stay out of the transaction.
                if self
                    .tabs
                    .iter()
                    .any(|tab| tab.is_busy() || tab.exporting.is_some())
                    || self.value_search.running()
                    || self.backup.running().is_some()
                {
                    self.notice = Some("Wait for queries and exports to finish or cancel them first.".into());
                    return;
                }
                if !self.can_begin() || self.import.is_some() || self.editing.is_some() {
                    return;
                }
                self.pending_edit = None;
                (Request::Begin, State::Opening)
            }
            Action::Commit => (Request::Commit, State::Committing),
            Action::RollBack => (Request::Rollback, State::RollingBack),
            Action::Stay => {
                self.leaving = None;
                self.closing = None;
                return;
            }
        };
        if matches!(action, Action::Begin) == self.transaction.is_none() && self.send(request) {
            self.notice = None;
            self.transaction = Some(Transaction { state, note: None });
        }
    }

    pub(super) fn on_transaction(&mut self, status: Status) -> Task<Message> {
        // A button may have been pressed while the news was on its way.
        let open = match &self.transaction {
            Some(Transaction {
                state: state @ (State::Committing | State::RollingBack),
                ..
            }) => *state,
            _ => State::Open,
        };
        let (state, note) = match status {
            Status::Opened => (open, None),
            Status::Restarted { failed: false } => (
                open,
                Some("That script saved the changes made so far. This is a new transaction.".into()),
            ),
            Status::Restarted { failed: true } => (
                open,
                Some(
                    "The failed script ended the transaction. This is a new one: check what was saved."
                        .into(),
                ),
            ),
            Status::NotCommitted { error, open: true } => {
                (State::Open, Some(format!("Not committed yet: {error}")))
            }
            Status::NotCommitted { error, open: false } => {
                (State::Over, Some(format!("The commit failed: {error}")))
            }
            Status::Ended { failed: true } => (
                State::Over,
                Some("The error ended the transaction and undid its changes.".into()),
            ),
            Status::Ended { failed: false } => (
                State::Over,
                Some("The script ended the transaction by itself.".into()),
            ),
            Status::Failed(error) => {
                self.transaction = None;
                self.notice = Some(format!("Could not begin a transaction: {error}"));
                return Task::none();
            }
            Status::Committed => return self.transaction_closed("Changes committed."),
            Status::RolledBack if self.in_transaction() => {
                return self.transaction_closed("Changes rolled back.")
            }
            Status::RolledBack => return self.transaction_closed(""),
        };
        if state != open {
            self.leaving = None;
            self.closing = None;
        }
        self.transaction = Some(Transaction { state, note });
        Task::none()
    }

    fn transaction_closed(&mut self, notice: &str) -> Task<Message> {
        self.transaction = None;
        if let Some(message) = self.leaving.take() {
            return self.update(*message);
        }
        if let Some(target) = self.closing.take() {
            return self.request_close_all(target);
        }
        // The preview on screen may show rows that no longer exist.
        let refresh = !self.home && !self.tab().is_busy() && self.tab().preview_of.is_some();
        let task = if refresh {
            self.refresh_preview()
        } else {
            Task::none()
        };
        self.notice = (!notice.is_empty()).then(|| notice.into());
        if std::mem::take(&mut self.stale_tables) {
            self.changed_table.clone_from(&self.notice);
            self.send(Request::RefreshTables);
        }
        task
    }

    /// Unsaved SQL comes first: one question at a time.
    fn asks_before_leaving(&self) -> bool {
        self.pending_close.is_none() && (self.leaving.is_some() || self.closing.is_some())
    }

    /// The bar above the tab while there is a transaction.
    pub(super) fn transaction_bar(&self) -> Option<Element<'_, Message>> {
        let transaction = self.transaction.as_ref()?;
        let state = transaction.state;
        let leaving = self.asks_before_leaving();
        let kind = match self.connection {
            ConnectionState::Connected { kind, .. } => Some(kind),
            _ => None,
        };
        let (title, detail) = match state {
            State::Opening => ("Starting a transaction…", ""),
            State::Committing => ("Committing…", ""),
            State::RollingBack => ("Rolling back…", ""),
            State::Over => ("The transaction is over", ""),
            State::Open if leaving => (
                "The transaction is still open",
                "Commit its changes or roll them back to continue.",
            ),
            State::Open => (
                "Transaction open",
                match kind {
                    Some(DriverKind::MySql | DriverKind::Oracle) => {
                        "Changes are saved when you commit. CREATE, ALTER and DROP commit by themselves."
                    }
                    Some(DriverKind::DuckDb) => {
                        "Changes are saved when you commit. In DuckDB, any error undoes them all."
                    }
                    _ => "Changes are saved when you commit.",
                },
            ),
        };
        let detail = match &transaction.note {
            Some(note) if !leaving => note,
            _ => detail,
        };
        let choice = |label, style: fn(&Theme, button::Status) -> button::Style, action| {
            button(text(label).size(12))
                .padding([5, 12])
                .style(style)
                .on_press(msg(action))
        };
        let bar = row![
            Icon::Commit.draw(16.0, if state == State::Over { ui::RED } else { ui::ORANGE }),
            column![
                text(title).size(13).font(ui::BOLD).color(ui::TEXT),
                (!detail.is_empty()).then(|| text(detail).size(12).color(ui::SOFT)),
            ]
            .spacing(2)
            .width(Fill),
            (state == State::Open).then(|| choice("Commit", ui::primary, Action::Commit)),
            matches!(state, State::Open | State::Committing).then(|| choice(
                "Roll back",
                ui::danger,
                Action::RollBack
            )),
            (state == State::Open && leaving).then(|| choice("Cancel", ui::secondary, Action::Stay)),
            (state == State::Over).then(|| choice("Close", ui::secondary, Action::RollBack)),
        ]
        .spacing(10)
        .align_y(Center);
        Some(
            container(bar)
                .padding([9, 14])
                .width(Fill)
                .style(ui::surface(ui::RAISED))
                .into(),
        )
    }
}
