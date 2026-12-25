//! Full-window list of the queries running on the server, with a stop button.
use crate::app::Message;
use crate::design::{self as ui, Icon};
use castordb_core::activity::Running;
use castordb_core::DriverKind;
use iced::widget::{column, container, row, scrollable, space, text, Column};
use iced::{Center, Element, Fill, Font};
use std::time::Duration;

/// How often the list is read again while it is open.
pub const EVERY: Duration = Duration::from_secs(2);
/// A longer list is slow to draw, and the oldest queries come first.
const SHOWN: usize = 200;

#[derive(Clone, Debug)]
pub enum Action {
    Open,
    Close,
    Refresh,
    /// Ask before stopping this query.
    Ask(Running),
    Keep,
    Stop(Running),
}

fn msg(action: Action) -> Message {
    Message::Activity(action)
}

/// SQLite and DuckDB run inside CastorDB: there is no server to ask.
pub fn available(kind: DriverKind) -> bool {
    !matches!(kind, DriverKind::Sqlite | DriverKind::LibSql | DriverKind::DuckDb)
}

pub struct View {
    pub id: u64,
    kind: DriverKind,
    read_only: bool,
    /// A request is on its way, so do not send another one.
    pub loading: bool,
    result: Option<Result<Vec<Running>, String>>,
    asked: Option<Running>,
    notice: Option<String>,
}

impl View {
    pub fn loading(id: u64, kind: DriverKind, read_only: bool) -> Self {
        Self {
            id,
            kind,
            read_only,
            loading: true,
            result: None,
            asked: None,
            notice: None,
        }
    }

    pub fn loaded(&mut self, result: Result<Vec<Running>, String>) {
        self.loading = false;
        self.result = Some(result);
    }

    pub fn ask(&mut self, query: Option<Running>) {
        self.asked = query;
        self.notice = None;
    }

    pub fn stopped(&mut self, result: Result<(), String>) {
        self.notice = Some(match result {
            Ok(()) => "The server was asked to stop the query.".into(),
            Err(error) => error,
        });
    }

    pub fn view(&self) -> Element<'_, Message> {
        let mut bar = row![
            Icon::Clock.draw(20.0, ui::ACCENT),
            text("Active queries").font(ui::BOLD).size(17),
        ]
        .align_y(Center)
        .spacing(10);
        if let Some(Ok(queries)) = &self.result {
            bar = bar.push(text(queries.len().to_string()).size(15).color(ui::SOFT));
        }
        bar = bar.push(space().width(Fill));
        if let Some(notice) = &self.notice {
            bar = bar.push(text(notice).size(13).color(ui::SOFT));
        }
        bar = bar
            .push(ui::action(Icon::Refresh, "Refresh", msg(Action::Refresh)).style(ui::secondary))
            .push(ui::action(Icon::Close, "Close", msg(Action::Close)));
        let body: Element<'_, Message> = match &self.result {
            None => note("Asking the server…"),
            Some(Err(error)) => note(error),
            Some(Ok(queries)) if queries.is_empty() => note("No other query is running now."),
            Some(Ok(queries)) => {
                let cards = queries.iter().take(SHOWN).map(|query| self.card(query));
                scrollable(container(Column::with_children(cards).spacing(10)).padding(16))
                    .width(Fill)
                    .height(Fill)
                    .into()
            }
        };
        let mut footer = String::from(match self.kind {
            DriverKind::SqlServer => {
                "Updated every 2 seconds. SQL Server asks for the VIEW SERVER STATE permission."
            }
            DriverKind::Oracle => {
                "Updated every 2 seconds. Oracle asks for SELECT_CATALOG_ROLE, and for ALTER SYSTEM to stop a query."
            }
            _ => {
                "Updated every 2 seconds. Without permission to see other users, the server lists \
                 only your own queries."
            }
        });
        if self.read_only {
            footer += " This connection is read-only, so it cannot stop them.";
        }
        column![
            container(bar)
                .padding([12, 16])
                .style(ui::surface(ui::PANEL))
                .width(Fill),
            ui::divider(),
            container(body).height(Fill),
            ui::divider(),
            container(text(footer).size(12).color(ui::MUTED)).padding([9, 16]),
        ]
        .height(Fill)
        .into()
    }

    fn card<'a>(&'a self, query: &'a Running) -> Element<'a, Message> {
        let who = [&query.user, &query.database, &query.client]
            .into_iter()
            .filter(|part| !part.is_empty())
            .map(String::as_str)
            .chain([query.id.as_str()])
            .collect::<Vec<_>>()
            .join("  ·  ");
        let mut details = Column::new()
            .spacing(6)
            .push(text(who).size(12).color(ui::SOFT).wrapping(WRAP))
            .push(
                text(query.sql.trim())
                    .size(13)
                    .font(Font::MONOSPACE)
                    .wrapping(WRAP),
            );
        if !query.state.is_empty() {
            details = details.push(text(&query.state).size(12).color(ui::ACCENT).wrapping(WRAP));
        }
        let asked = self
            .asked
            .as_ref()
            .is_some_and(|asked| asked.id == query.id && asked.sql == query.sql);
        let buttons: Element<'a, Message> = if self.read_only {
            space().into()
        } else if asked {
            let effect = match self.kind {
                DriverKind::SqlServer => "This ends the whole session and rolls back its transaction.",
                _ => "The server cancels the query. Its connection stays open.",
            };
            column![
                text(effect).size(12).color(ui::SOFT),
                row![
                    ui::action(Icon::Stop, "Stop it", msg(Action::Stop(query.clone()))),
                    ui::action(Icon::Close, "Keep", msg(Action::Keep)).style(ui::secondary),
                ]
                .spacing(8)
            ]
            .spacing(8)
            .width(220)
            .into()
        } else {
            ui::action(Icon::Stop, "Stop", msg(Action::Ask(query.clone())))
                .style(ui::secondary)
                .into()
        };
        container(
            row![
                text(elapsed(query.seconds)).size(15).font(ui::BOLD).width(96),
                details.width(Fill),
                buttons,
            ]
            .spacing(14),
        )
        .padding(14)
        .width(Fill)
        .style(ui::frame(ui::PANEL, ui::LINE))
        .into()
    }
}

const WRAP: text::Wrapping = text::Wrapping::WordOrGlyph;

fn note(label: &str) -> Element<'_, Message> {
    container(text(label).color(ui::SOFT)).center(Fill).into()
}

fn elapsed(seconds: f64) -> String {
    let whole = seconds.max(0.0) as u64;
    match (whole / 3600, whole / 60 % 60, whole % 60) {
        (0, 0, _) => format!("{:.1} s", seconds.max(0.0)),
        (0, minutes, seconds) => format!("{minutes} min {seconds} s"),
        (hours, minutes, _) => format!("{hours} h {minutes} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_times_drop_their_small_units() {
        assert_eq!(elapsed(-0.2), "0.0 s");
        assert_eq!(elapsed(4.26), "4.3 s");
        assert_eq!(elapsed(75.9), "1 min 15 s");
        assert_eq!(elapsed(7_500.0), "2 h 5 min");
    }
}
