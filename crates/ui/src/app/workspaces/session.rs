//! One opt-in recovery file for the whole desktop, with at most one writer.
use super::*;
use iced::widget::column;
use snapshot::Snapshot;
use store::Store;

mod snapshot;
mod store;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Session {
    store: Option<Arc<Store>>,
    loading: bool,
    changing: bool,
    writing: bool,
    dirty: bool,
    confirm: Option<window::Id>,
    quitting: Option<window::Id>,
}

#[derive(Clone)]
pub enum Command {
    Loaded(Result<Option<(Arc<Store>, Snapshot)>, String>),
    Enabled(Result<(Arc<Store>, bool), String>),
    Disabled(Result<(), String>),
    Tick,
    Written(Result<bool, String>),
    Keep,
    Review,
    Cancel,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Session")
    }
}

fn background<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
    done: fn(Result<T, String>) -> Command,
) -> Task<Action> {
    Task::perform(history::run_blocking(work), move |result| {
        Action::Session(done(result))
    })
}

impl Session {
    pub(super) fn subscription(&self) -> Subscription<Action> {
        if self.store.is_some() {
            iced::time::every(std::time::Duration::from_secs(3)).map(|_| Action::Session(Command::Tick))
        } else {
            Subscription::none()
        }
    }

    pub(super) fn view(&self) -> Option<Element<'_, Action>> {
        let content = if self.confirm.is_some() {
            column![
                text("Keep unsaved SQL drafts?").font(ui::BOLD).size(22),
                text("Restore all workspaces on the next launch without writing to your SQL files.")
                    .size(14)
                    .color(ui::SOFT),
                row![
                    button("Keep drafts and quit")
                        .style(ui::primary)
                        .on_press(Action::Session(Command::Keep)),
                    button("Review tabs")
                        .style(ui::secondary)
                        .on_press(Action::Session(Command::Review)),
                    button("Cancel")
                        .style(ui::quiet)
                        .on_press(Action::Session(Command::Cancel)),
                ]
                .spacing(10),
            ]
            .spacing(18)
            .max_width(460)
        } else if self.loading || self.quitting.is_some() {
            column![text(if self.loading {
                "Restoring SQL tabs…"
            } else {
                "Saving session…"
            })]
        } else {
            return None;
        };
        Some(container(content).padding(24).center(Fill).into())
    }
}

impl Desktop {
    pub(super) fn load_session(&mut self) -> Task<Action> {
        // A file/URL passed to the CLI opens an isolated window.
        if self.current().app.startup.is_some() {
            return Task::none();
        }
        self.session.loading = true;
        background(Store::load, Command::Loaded)
    }

    fn set_option(&mut self, value: Option<bool>) {
        for workspace in &mut self.workspaces {
            workspace.app.session_enabled = value;
        }
    }

    pub fn update(&mut self, action: Action) -> Task<Action> {
        match action {
            Action::System(mode) => {
                ui::set_system(mode);
                for workspace in &self.workspaces {
                    if let Some(diagram) = &workspace.app.diagram {
                        diagram.repaint();
                    }
                }
                return Task::none();
            }
            // Handled here so that it works on every screen.
            Action::Current(Message::Zoom(change)) | Action::Scoped(_, Message::Zoom(change)) => {
                ui::change_zoom(change);
                let id = self.current().id;
                let app = self.active_app();
                app.notice = Some(format!("Zoom {}%", ui::zoom()));
                return app.save_look().map(move |message| Action::Scoped(id, message));
            }
            Action::Session(command) => return self.session_command(command),
            Action::Current(Message::Cancel) if self.session.confirm.is_some() => {
                self.session.confirm = None;
                return Task::none();
            }
            Action::Current(Message::CloseWindow(id)) if self.session.loading => return window::close(id),
            Action::Current(_)
                if self.session.loading
                    || self.session.quitting.is_some()
                    || self.session.confirm.is_some() =>
            {
                return Task::none()
            }
            Action::Current(Message::CloseWindow(_)) if self.session.changing => {
                self.active_app().notice = Some("Wait for the session setting to finish saving.".into());
                return Task::none();
            }
            Action::Current(Message::CloseWindow(id))
                if self.session.store.is_some()
                    && self.current().can_switch()
                    && self.workspaces.iter().any(Workspace::dirty) =>
            {
                self.session.confirm = Some(id);
                return Task::none();
            }
            Action::Current(Message::SetSession(value)) | Action::Scoped(_, Message::SetSession(value)) => {
                if self.current().app.session_enabled != Some(!value) {
                    return Task::none();
                }
                self.set_option(None);
                self.session.changing = true;
                if value {
                    self.session.dirty = false;
                    let snapshot = Snapshot::capture(self);
                    return background(move || Store::enable(snapshot), Command::Enabled);
                }
                return self.disable_session();
            }
            // Panning a diagram and scrolling through results must not cause
            // periodic copies of the editor buffers.
            Action::Current(ref message) | Action::Scoped(_, ref message) => {
                if self.session.store.is_some() || self.session.changing {
                    self.session.dirty |= match message {
                        Message::GridScrolled(_)
                        | Message::GridSelect(_)
                        | Message::GridKey(_)
                        | Message::SwitchPane(_)
                        | Message::Tab { .. }
                        | Message::Diagram(_)
                        | Message::Grid(_)
                        | Message::EngineReady(_)
                        | Message::ProfilesLoaded(_)
                        | Message::HistoryLoaded(_)
                        | Message::HistorySaved(_)
                        | Message::Format(formatting::Action::Loaded(_)) => false,
                        Message::Engine(event) => matches!(event, Event::Connected { .. }),
                        _ => true,
                    };
                }
            }
            _ => self.session.dirty = true,
        }
        self.route(action)
    }

    fn disable_session(&mut self) -> Task<Action> {
        if self.session.writing {
            return Task::none();
        }
        let Some(store) = self.session.store.clone() else {
            return Task::none();
        };
        background(move || store.disable(), Command::Disabled)
    }

    pub(super) fn finish_session(&mut self, id: window::Id) -> Task<Action> {
        if self.session.store.is_none() {
            return window::close(id);
        }
        self.session.quitting = Some(id);
        self.session.dirty = true;
        self.save_session()
    }

    fn save_session(&mut self) -> Task<Action> {
        if self.session.writing || self.session.changing || !self.session.dirty {
            return Task::none();
        }
        let Some(store) = self.session.store.clone() else {
            return Task::none();
        };
        let snapshot = Snapshot::capture(self);
        self.session.writing = true;
        self.session.dirty = false;
        background(move || store.write(snapshot), Command::Written)
    }

    fn session_command(&mut self, command: Command) -> Task<Action> {
        match command {
            Command::Loaded(result) => {
                self.session.loading = false;
                match result {
                    Ok(Some((store, snapshot))) => {
                        self.session.store = Some(store);
                        self.set_option(Some(true));
                        return snapshot.restore(self);
                    }
                    Ok(None) => self.set_option(Some(false)),
                    Err(error) => self.active_app().notice = Some(error),
                }
            }
            Command::Enabled(result) => {
                self.session.changing = false;
                self.set_option(Some(result.is_ok()));
                match result {
                    Ok((store, excluded)) => {
                        self.session.store = Some(store);
                        self.save_notice(Ok(excluded));
                    }
                    Err(error) => self.active_app().notice = Some(error),
                }
            }
            Command::Disabled(result) => {
                self.session.changing = false;
                self.set_option(Some(result.is_err()));
                match result {
                    Ok(()) => {
                        self.session.store = None;
                        self.active_app().notice = Some("Session recovery copy deleted.".into());
                    }
                    Err(error) => self.active_app().notice = Some(error),
                }
            }
            Command::Tick => return self.save_session(),
            Command::Written(result) => {
                self.session.writing = false;
                // Only disabling can overlap an in-flight write.
                if self.session.changing {
                    return self.disable_session();
                }
                if let Some(window) = self.session.quitting {
                    if self.session.dirty {
                        return self.save_session();
                    }
                    self.session.quitting = None;
                    // Without drafts to lose, a failed save must not keep the window open.
                    let close = match &result {
                        Ok(excluded) => !excluded,
                        Err(_) => !self.workspaces.iter().any(Workspace::dirty),
                    };
                    if close {
                        return window::close(window);
                    }
                }
                self.save_notice(result);
            }
            Command::Keep | Command::Review | Command::Cancel => {
                if let Some(window) = self.session.confirm.take() {
                    match command {
                        Command::Keep => return self.finish_session(window),
                        Command::Review => return self.route(Action::Current(Message::CloseWindow(window))),
                        _ => {}
                    }
                }
            }
        }
        Task::none()
    }

    fn save_notice(&mut self, result: Result<bool, String>) {
        self.active_app().notice = Some(match result {
            Ok(true) => {
                "Drafts with possible credentials were excluded. Save or discard them before quitting.".into()
            }
            Ok(false) => return,
            Err(error) => error,
        });
    }
}
