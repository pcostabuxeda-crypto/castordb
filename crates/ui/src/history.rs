//! Query history: every statement run from the editor, with when, where, how
//! long, how many rows and how it ended. Kept in `history.toml` in the user's
//! data directory unless the user turns that off. Passwords in the SQL are
//! replaced with `***` before an entry is made.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use castordb_core::engine::QueryId;
use castordb_core::sql::{tokenize, LexState, TokenKind};
use iced::widget::{button, checkbox, column, container, row, space, text, text_input, tooltip, Column};
use iced::{Border, Color, Element, Fill, Font, Theme};
use serde::{Deserialize, Serialize};

use crate::app::Message;
use crate::design::{self as ui, Icon};

const FILE_NAME: &str = "history.toml";
/// Entries kept besides favorites, which are never dropped.
const MAX_ENTRIES: usize = 500;
/// shortcut: scripts larger than this are not recorded; store a reference instead if users ask.
const MAX_SQL_BYTES: usize = 256 * 1024;
const REDACTED: &str = "***";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Success,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub sql: String,
    /// Start time, in seconds since the Unix epoch.
    pub at: u64,
    pub connection: String,
    pub duration_ms: u64,
    /// Rows returned (or affected); `None` if unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    /// More rows were available than the first page counted in `rows`.
    #[serde(default)]
    pub more_rows: bool,
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub favorite: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryFile {
    #[serde(default = "enabled")]
    pub persist: bool,
    #[serde(default, rename = "entry")]
    pub entries: Vec<Entry>,
}

fn enabled() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Favorites,
    Failed,
}

#[derive(Debug, Clone)]
pub enum Action {
    Search(String),
    Filter(Filter),
    ToggleFavorite(u64),
    Persist(bool),
    Clear,
    ConfirmClear,
    CancelClear,
}

/// A query sent from the editor whose first result has not arrived yet.
struct Running {
    sql: String,
    /// Values removed from `sql`, to scrub them from error messages too.
    secrets: Vec<String>,
    connection: String,
    at: u64,
    started: Instant,
}

/// How a run ended, as reported by the engine.
pub enum Outcome<'a> {
    /// The first page: its rows, whether it was the last one, rows affected.
    Page {
        rows: usize,
        done: bool,
        affected: Option<u64>,
    },
    Failed(&'a str),
    Cancelled,
}

#[derive(Default)]
pub struct History {
    /// Newest first.
    pub entries: Vec<Entry>,
    pub persist: bool,
    pub search: String,
    pub filter: Filter,
    pub pending_clear: bool,
    running: HashMap<QueryId, Running>,
    store: Option<HistoryStore>,
    generation: u64,
}

impl History {
    pub fn new(store: Option<HistoryStore>) -> Self {
        Self {
            persist: true,
            store,
            ..Self::default()
        }
    }

    /// Notes that query `id` was sent from the editor.
    pub fn start(&mut self, id: QueryId, sql: &str, connection: &str) {
        if sql.len() > MAX_SQL_BYTES {
            return;
        }
        let (sql, secrets) = redact(sql);
        self.running.insert(
            id,
            Running {
                sql,
                secrets,
                connection: connection.to_owned(),
                at: now(),
                started: Instant::now(),
            },
        );
    }

    /// Drops a query that was released before it reported back.
    pub fn forget(&mut self, id: QueryId) {
        self.running.remove(&id);
    }

    /// Records how query `id` ended; returns `true` if an entry was added.
    pub fn finish(&mut self, id: QueryId, outcome: Outcome<'_>) -> bool {
        let Some(run) = self.running.remove(&id) else {
            return false;
        };
        let (status, rows, more_rows, error) = match outcome {
            Outcome::Page { rows, done, affected } => {
                // A completed SELECT can also report zero affected rows.
                // Prefer returned rows, falling back to the DML count.
                let count = if rows == 0 {
                    affected.unwrap_or(0)
                } else {
                    rows as u64
                };
                (Status::Success, Some(count), !done, None)
            }
            Outcome::Failed(error) => {
                let error = run.secrets.iter().fold(error.to_owned(), |error, secret| {
                    error.replace(secret.as_str(), REDACTED)
                });
                (Status::Failed, None, false, Some(error))
            }
            Outcome::Cancelled => (Status::Cancelled, None, false, None),
        };
        let id = self.entries.iter().map(|entry| entry.id).max().unwrap_or(0) + 1;
        self.entries.insert(
            0,
            Entry {
                id,
                sql: run.sql,
                at: run.at,
                connection: run.connection,
                duration_ms: u64::try_from(run.started.elapsed().as_millis()).unwrap_or(u64::MAX),
                rows,
                more_rows,
                status,
                error,
                favorite: false,
            },
        );
        self.trim();
        true
    }

    /// Keeps every favorite and the newest `MAX_ENTRIES` other entries.
    fn trim(&mut self) {
        let mut others = 0;
        self.entries.retain(|entry| {
            if entry.favorite {
                return true;
            }
            others += 1;
            others <= MAX_ENTRIES
        });
    }

    /// Stops saving, e.g. because the existing file could not be read.
    pub fn disable_store(&mut self) {
        self.store = None;
    }

    /// Adds what was saved on disk after anything recorded since start-up.
    pub fn loaded(&mut self, file: HistoryFile) {
        self.persist = file.persist;
        let offset = file.entries.iter().map(|entry| entry.id).max().unwrap_or(0);
        for entry in &mut self.entries {
            entry.id += offset;
        }
        self.entries.extend(file.entries);
        self.trim();
    }

    pub fn entry(&self, id: u64) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// Applies a panel action; returns `true` if the history changed and should be saved.
    pub fn update(&mut self, action: Action) -> bool {
        match action {
            Action::Search(search) => self.search = search,
            Action::Filter(filter) => self.filter = filter,
            Action::ToggleFavorite(id) => {
                if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) {
                    entry.favorite = !entry.favorite;
                    self.trim();
                    return true;
                }
            }
            Action::Persist(persist) => {
                self.persist = persist;
                return true;
            }
            Action::Clear => self.pending_clear = true,
            Action::CancelClear => self.pending_clear = false,
            Action::ConfirmClear => {
                self.pending_clear = false;
                self.entries.retain(|entry| entry.favorite);
                return true;
            }
        }
        false
    }

    /// Entries matching the search text and the filter, newest first.
    pub fn visible(&self) -> impl Iterator<Item = &Entry> {
        let needle = self.search.trim().to_lowercase();
        self.entries.iter().filter(move |entry| {
            let kept = match self.filter {
                Filter::All => true,
                Filter::Favorites => entry.favorite,
                Filter::Failed => entry.status == Status::Failed,
            };
            kept && (needle.is_empty()
                || entry.sql.to_lowercase().contains(&needle)
                || entry.connection.to_lowercase().contains(&needle))
        })
    }

    /// What to write: with persistence off, only the setting itself.
    pub fn snapshot(&mut self) -> Option<(HistoryStore, HistoryFile, u64)> {
        let store = self.store.clone()?;
        self.generation += 1;
        let file = HistoryFile {
            persist: self.persist,
            entries: if self.persist {
                self.entries.clone()
            } else {
                Vec::new()
            },
        };
        Some((store, file, self.generation))
    }

    pub fn view(&self) -> Element<'_, Message> {
        let header = row![
            ui::heading("QUERY HISTORY").width(Fill),
            text(match self.entries.len() {
                1 => "1 query".to_owned(),
                count => format!("{count} queries"),
            })
            .size(12)
            .color(ui::MUTED),
        ]
        .align_y(iced::Center);
        let search = text_input("Search queries or connections", &self.search)
            .style(ui::input)
            .size(13)
            .padding(8)
            .on_input(|search| Message::History(Action::Search(search)));
        let filters = [
            (Filter::All, "All"),
            (Filter::Favorites, "Favorites"),
            (Filter::Failed, "Failed"),
        ]
        .into_iter()
        .fold(row![].spacing(4), |filters, (filter, label)| {
            filters.push(
                button(text(label).size(12))
                    .padding([4, 10])
                    .style(if self.filter == filter {
                        ui::selected
                    } else {
                        ui::quiet
                    })
                    .on_press(Message::History(Action::Filter(filter))),
            )
        });

        let now = now();
        let list = self.visible().fold(Column::new().spacing(6), |list, entry| {
            list.push(entry_card(entry, now))
        });
        let list: Element<'_, Message> = if self.visible().next().is_none() {
            let hint = if self.entries.is_empty() {
                "Queries you run from the editor appear here."
            } else {
                "No query matches."
            };
            text(hint).size(12).color(ui::MUTED).into()
        } else {
            list.into()
        };

        let persist = checkbox(self.persist)
            .label("Save history on this computer")
            .on_toggle(|persist| Message::History(Action::Persist(persist)))
            .size(14)
            .text_size(12);
        let clear: Element<'_, Message> = if self.pending_clear {
            row![
                text("Clear all but favorites?").size(12).width(Fill),
                button(text("Clear").size(11))
                    .style(button::danger)
                    .on_press(Message::History(Action::ConfirmClear)),
                button(text("Keep").size(11))
                    .style(ui::secondary)
                    .on_press(Message::History(Action::CancelClear)),
            ]
            .spacing(4)
            .align_y(iced::Center)
            .into()
        } else {
            ui::action(Icon::Trash, "Clear history", Message::History(Action::Clear))
                .on_press_maybe(
                    self.entries
                        .iter()
                        .any(|entry| !entry.favorite)
                        .then_some(Message::History(Action::Clear)),
                )
                .into()
        };

        column![header, search, filters, list, ui::divider(), persist, clear]
            .spacing(12)
            .into()
    }
}

fn entry_card(entry: &Entry, now: u64) -> Element<'_, Message> {
    let (color, status) = match entry.status {
        Status::Success => (ui::ACCENT, "Success"),
        Status::Failed => (ui::RED, "Failed"),
        Status::Cancelled => (ui::ORANGE, "Cancelled"),
    };
    let rows = match (entry.rows, entry.more_rows) {
        (Some(rows), true) => format!(" · {rows}+ rows"),
        (Some(1), false) => String::from(" · 1 row"),
        (Some(rows), false) => format!(" · {rows} rows"),
        (None, _) => String::new(),
    };
    let meta = format!("{} · {}{rows}", when(entry.at, now), duration(entry.duration_ms));
    let mut details = column![
        text(sql_preview(&entry.sql))
            .font(Font::MONOSPACE)
            .size(12)
            .color(ui::TEXT),
        text(entry.connection.as_str()).size(11).color(ui::SOFT),
        text(meta).size(11).color(ui::MUTED),
    ]
    .spacing(3)
    .width(Fill);
    if let Some(error) = &entry.error {
        details = details.push(text(first_line(error, 90)).size(11).color(ui::RED));
    }
    let open = tooltip(
        button(
            row![
                tooltip(status_dot(color), text(status).size(12), tooltip::Position::Top)
                    .style(ui::frame(ui::RAISED, ui::LINE))
                    .padding(6),
                details
            ]
            .spacing(9),
        )
        .style(ui::quiet)
        .padding([7, 8])
        .width(Fill)
        .on_press(Message::OpenHistoryEntry(entry.id)),
        text("Open in a new tab").size(12),
        tooltip::Position::Bottom,
    )
    .style(ui::frame(ui::RAISED, ui::LINE))
    .padding(6);
    let star = button(Icon::Star.draw(15.0, if entry.favorite { ui::ORANGE } else { ui::MUTED }))
        .padding(5)
        .style(ui::quiet)
        .on_press(Message::History(Action::ToggleFavorite(entry.id)));
    container(row![open, star].align_y(iced::Top))
        .style(ui::frame(ui::PANEL, ui::LINE))
        .into()
}

fn status_dot(color: Color) -> Element<'static, Message> {
    let dot = container(space())
        .width(8)
        .height(8)
        .style(move |_: &Theme| container::Style {
            background: Some(color.into()),
            border: Border::default().rounded(4),
            ..container::Style::default()
        });
    container(dot).padding([5, 0]).into()
}

/// First non-empty line, cut at `max` characters, with `…` if anything was left out.
fn first_line(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    let line = trimmed.lines().next().unwrap_or_default().trim();
    let mut out: String = line.chars().take(max).collect();
    if out.len() < trimmed.len() {
        out.push('…');
    }
    out
}

fn sql_preview(sql: &str) -> String {
    first_line(sql, 70)
}

fn duration(ms: u64) -> String {
    match ms {
        0..=999 => format!("{ms} ms"),
        1_000..=59_999 => format!("{:.1} s", ms as f64 / 1000.0),
        _ => format!("{} min {} s", ms / 60_000, ms % 60_000 / 1000),
    }
}

/// Relative for the last week, then the calendar date.
fn when(at: u64, now: u64) -> String {
    let ago = now.saturating_sub(at);
    match ago {
        0..=59 => String::from("just now"),
        60..=3_599 => format!("{} min ago", ago / 60),
        3_600..=86_399 => format!("{} h ago", ago / 3_600),
        86_400..=604_799 => format!("{} d ago", ago / 86_400),
        // shortcut: the date is in UTC (no time zone database); fine for entries over a week old.
        _ => civil_date(at),
    }
}

/// `YYYY-MM-DD` for a Unix time (Howard Hinnant's `civil_from_days`).
fn civil_date(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// Replaces credentials in `sql` with `***`: string literals after `PASSWORD`
/// or `IDENTIFIED BY`, `password=` values in connection strings and the
/// password in `scheme://user:password@host` URLs. Returns the redacted SQL
/// and the removed values.
pub fn redact(sql: &str) -> (String, Vec<String>) {
    let mut secrets: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let mut previous: Vec<String> = Vec::new();
    for token in tokenize(sql, &mut LexState::Normal) {
        let piece = &sql[token.range.clone()];
        match token.kind {
            TokenKind::Comment => continue,
            TokenKind::String => {
                let last = previous.last().map(String::as_str);
                let before = previous
                    .len()
                    .checked_sub(2)
                    .map(|index| previous[index].as_str());
                let literal =
                    matches!(last, Some("PASSWORD")) || (last == Some("BY") && before == Some("IDENTIFIED"));
                if literal {
                    let body = literal_body(piece);
                    if !body.is_empty() {
                        // `body` is a sub-slice of `piece`: its offset is exact.
                        let start = token.range.start + (body.as_ptr() as usize - piece.as_ptr() as usize);
                        secrets.push((start..start + body.len(), body.to_owned()));
                    }
                } else {
                    for range in embedded_secrets(piece) {
                        let absolute = token.range.start + range.start..token.range.start + range.end;
                        secrets.push((absolute, piece[range].to_owned()));
                    }
                }
            }
            _ => {}
        }
        previous.push(piece.to_ascii_uppercase());
    }
    let mut out = sql.to_owned();
    for (range, _) in secrets.iter().rev() {
        out.replace_range(range.clone(), REDACTED);
    }
    let mut values: Vec<String> = secrets.into_iter().map(|(_, value)| value).collect();
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    values.dedup();
    (out, values)
}

/// The text inside `'...'`, `E'...'` or `$tag$...$tag$`.
fn literal_body(literal: &str) -> &str {
    if let Some(rest) = literal.strip_prefix('$') {
        let Some(tag_end) = rest.find('$') else {
            return "";
        };
        let delimiter = &literal[..tag_end + 2];
        return literal[delimiter.len()..]
            .strip_suffix(delimiter)
            .unwrap_or(&literal[delimiter.len()..]);
    }
    let inner = literal.trim_start_matches(|c: char| c != '\'');
    let inner = inner.strip_prefix('\'').unwrap_or(inner);
    inner.strip_suffix('\'').unwrap_or(inner)
}

/// Byte ranges of `password=...` values and URL passwords inside a string literal.
pub(crate) fn embedded_secrets(literal: &str) -> Vec<std::ops::Range<usize>> {
    let lower = literal.to_ascii_lowercase();
    let mut found = Vec::new();
    for key in ["password=", "pwd=", "passwd="] {
        let mut from = 0;
        while let Some(at) = lower[from..].find(key) {
            let start = from + at + key.len();
            let end = literal[start..]
                .find(|c: char| c.is_whitespace() || c == ';' || c == '\'' || c == '&')
                .map_or(literal.len(), |offset| start + offset);
            if end > start {
                found.push(start..end);
            }
            from = end.max(start);
        }
    }
    let mut from = 0;
    while let Some(at) = literal[from..].find("://") {
        let start = from + at + 3;
        let authority_end = literal[start..]
            .find(|c: char| c == '/' || c.is_whitespace() || c == '\'')
            .map_or(literal.len(), |offset| start + offset);
        if let Some(at_sign) = literal[start..authority_end].rfind('@') {
            if let Some(colon) = literal[start..start + at_sign].find(':') {
                let secret = start + colon + 1..start + at_sign;
                if !secret.is_empty() {
                    found.push(secret);
                }
            }
        }
        from = authority_end;
    }
    found.sort_by_key(|range| range.start);
    found.dedup_by(|later, earlier| later.start < earlier.end);
    found
}

/// Reads and writes `history.toml`. Writes are ordered: a snapshot older than
/// one already written is skipped, so a slow save never undoes a newer one.
#[derive(Debug, Clone)]
pub struct HistoryStore {
    path: PathBuf,
    written: Arc<Mutex<u64>>,
}

impl HistoryStore {
    /// `<data dir>/CastorDB/history.toml` for the current user.
    pub fn default_location() -> Option<Self> {
        directories::ProjectDirs::from("", "", "CastorDB")
            .map(|dirs| Self::at(dirs.data_dir().join(FILE_NAME)))
    }

    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            written: Arc::new(Mutex::new(0)),
        }
    }

    /// The saved history; a missing file means an empty one with saving on.
    pub fn load(&self) -> Result<HistoryFile, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => toml::from_str(&text)
                .map_err(|error| format!("{} is not a valid history file: {error}", self.path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HistoryFile {
                persist: true,
                entries: Vec::new(),
            }),
            Err(error) => Err(format!("could not read {}: {error}", self.path.display())),
        }
    }

    /// Replaces the file atomically with snapshot number `generation`.
    pub fn save(&self, file: &HistoryFile, generation: u64) -> Result<(), String> {
        let io = |error: std::io::Error| format!("could not write {}: {error}", self.path.display());
        // A poisoned lock only means another save panicked; the number is still valid.
        let mut written = self
            .written
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if generation < *written {
            return Ok(());
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let text = toml::to_string_pretty(file).map_err(|error| error.to_string())?;
        let temporary = self.path.with_extension("toml.tmp");
        std::fs::write(&temporary, text).map_err(io)?;
        std::fs::rename(&temporary, &self.path).map_err(io)?;
        *written = generation;
        Ok(())
    }
}

/// Runs blocking history I/O on tokio's blocking pool.
pub async fn run_blocking<T, F>(work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(format!("background task failed: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_redacted() {
        let cases = [
            (
                "CREATE USER app WITH PASSWORD 's3cr3t';",
                "CREATE USER app WITH PASSWORD '***';",
            ),
            (
                "alter role app encrypted password 'it''s' valid until 'infinity'",
                "alter role app encrypted password '***' valid until 'infinity'",
            ),
            (
                "ALTER USER app IDENTIFIED BY 'pw'",
                "ALTER USER app IDENTIFIED BY '***'",
            ),
            (
                "CREATE ROLE r PASSWORD $$dollar$$",
                "CREATE ROLE r PASSWORD $$***$$",
            ),
            (
                "SELECT dblink_connect('host=db user=app password=hunter2 dbname=x')",
                "SELECT dblink_connect('host=db user=app password=*** dbname=x')",
            ),
            (
                "SELECT 'postgres://app:hunter2@db:5432/x' AS url",
                "SELECT 'postgres://app:***@db:5432/x' AS url",
            ),
        ];
        for (sql, expected) in cases {
            assert_eq!(redact(sql).0, expected, "{sql}");
        }
        let plain = "SELECT 'password' AS word, name FROM users -- password 'x'";
        assert_eq!(redact(plain), (plain.to_owned(), Vec::new()));
    }

    #[test]
    fn error_messages_lose_the_secret_too() {
        let mut history = History::new(None);
        history.start(1, "ALTER ROLE app PASSWORD 'hunter2' x", "pg");
        assert!(history.finish(1, Outcome::Failed("syntax error near \"hunter2\"")));
        let entry = &history.entries[0];
        assert_eq!(entry.sql, "ALTER ROLE app PASSWORD '***' x");
        assert_eq!(entry.error.as_deref(), Some("syntax error near \"***\""));
        assert_eq!(entry.status, Status::Failed);
    }

    #[test]
    fn completed_select_counts_returned_rows_even_when_no_rows_were_affected() {
        let mut history = History::new(None);
        history.start(1, "SELECT * FROM products", "catalog.db");
        history.finish(
            1,
            Outcome::Page {
                rows: 31,
                done: true,
                affected: Some(0),
            },
        );
        assert_eq!(history.entries[0].rows, Some(31));
        assert!(!history.entries[0].more_rows);
    }

    #[test]
    fn runs_are_recorded_once_with_rows_and_status() {
        let mut history = History::new(None);
        history.start(1, "SELECT 1", "shop.db");
        assert!(history.finish(
            1,
            Outcome::Page {
                rows: 500,
                done: false,
                affected: None
            }
        ));
        // Later pages of the same query add nothing.
        assert!(!history.finish(
            1,
            Outcome::Page {
                rows: 10,
                done: true,
                affected: None
            }
        ));
        history.start(2, "DELETE FROM t", "shop.db");
        history.finish(
            2,
            Outcome::Page {
                rows: 0,
                done: true,
                affected: Some(7),
            },
        );
        history.start(3, "SELECT pg_sleep(9)", "shop.db");
        history.finish(3, Outcome::Cancelled);
        history.start(4, "SELECT 2", "shop.db");
        history.forget(4);
        assert!(!history.finish(4, Outcome::Cancelled));

        let entries: Vec<_> = history
            .entries
            .iter()
            .map(|entry| (entry.sql.as_str(), entry.rows, entry.more_rows, entry.status))
            .collect();
        assert_eq!(
            entries,
            [
                ("SELECT pg_sleep(9)", None, false, Status::Cancelled),
                ("DELETE FROM t", Some(7), false, Status::Success),
                ("SELECT 1", Some(500), true, Status::Success),
            ]
        );
    }

    #[test]
    fn search_filters_favorites_and_clearing() {
        let mut history = History::new(None);
        for (id, sql) in [
            (1, "SELECT * FROM customers"),
            (2, "SELECT * FROM orders"),
            (3, "bad"),
        ] {
            history.start(id, sql, if id == 2 { "pg@prod" } else { "shop.db" });
            let outcome = if id == 3 {
                Outcome::Failed("syntax error")
            } else {
                Outcome::Page {
                    rows: 1,
                    done: true,
                    affected: None,
                }
            };
            history.finish(id, outcome);
        }
        let sqls = |history: &History| {
            history
                .visible()
                .map(|entry| entry.sql.clone())
                .collect::<Vec<_>>()
        };
        history.update(Action::Search("CUSTOMERS".into()));
        assert_eq!(sqls(&history), ["SELECT * FROM customers"]);
        history.update(Action::Search("prod".into()));
        assert_eq!(sqls(&history), ["SELECT * FROM orders"]);
        history.update(Action::Search(String::new()));
        history.update(Action::Filter(Filter::Failed));
        assert_eq!(sqls(&history), ["bad"]);

        let orders = history.entries[1].id;
        assert!(history.update(Action::ToggleFavorite(orders)));
        history.update(Action::Filter(Filter::Favorites));
        assert_eq!(sqls(&history), ["SELECT * FROM orders"]);

        assert!(!history.update(Action::Clear));
        assert!(history.pending_clear);
        assert!(history.update(Action::ConfirmClear));
        history.update(Action::Filter(Filter::All));
        assert_eq!(sqls(&history), ["SELECT * FROM orders"]);
    }

    #[test]
    fn favorites_survive_the_size_limit() {
        let mut history = History::new(None);
        history.start(0, "SELECT 'keep'", "db");
        history.finish(0, Outcome::Cancelled);
        let keep = history.entries[0].id;
        history.update(Action::ToggleFavorite(keep));
        for id in 1..=(MAX_ENTRIES as u64 + 20) {
            history.start(id, "SELECT 1", "db");
            history.finish(id, Outcome::Cancelled);
        }
        assert_eq!(history.entries.len(), MAX_ENTRIES + 1);
        assert!(history.entry(keep).is_some_and(|entry| entry.favorite));
    }

    #[test]
    fn store_round_trip_respects_persistence_and_order() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = HistoryStore::at(dir.path().join("nested").join(FILE_NAME));
        assert_eq!(
            store.load().expect("missing file"),
            HistoryFile {
                persist: true,
                entries: Vec::new()
            }
        );

        let mut history = History::new(Some(store.clone()));
        history.start(1, "SELECT 'a\nb'", "shop.db");
        history.finish(
            1,
            Outcome::Page {
                rows: 2,
                done: true,
                affected: None,
            },
        );
        let (_, newer, generation) = history.snapshot().expect("snapshot");
        store.save(&newer, generation).expect("save");
        // An older snapshot finishing late must not overwrite the newer one.
        store
            .save(&HistoryFile::default(), generation - 1)
            .expect("stale save");
        assert_eq!(store.load().expect("load"), newer);

        history.update(Action::Persist(false));
        let (_, off, generation) = history.snapshot().expect("snapshot");
        store.save(&off, generation).expect("save");
        let saved = store.load().expect("load");
        assert!(!saved.persist && saved.entries.is_empty());

        let mut restarted = History::new(Some(store.clone()));
        restarted.start(9, "SELECT 9", "db");
        restarted.finish(9, Outcome::Cancelled);
        restarted.loaded(newer);
        assert_eq!(restarted.entries.len(), 2);
        assert_eq!(restarted.entries[0].sql, "SELECT 9");
        assert_ne!(restarted.entries[0].id, restarted.entries[1].id);
    }

    #[test]
    fn dates_and_durations_read_naturally() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(1_797_640_000), "2026-12-19");
        assert_eq!(when(1_000, 1_030), "just now");
        assert_eq!(when(1_000, 1_000 + 7_200), "2 h ago");
        assert_eq!(duration(42), "42 ms");
        assert_eq!(duration(1_500), "1.5 s");
        assert_eq!(duration(125_000), "2 min 5 s");
        assert_eq!(first_line("\n  SELECT 1\nFROM t", 70), "SELECT 1…");
    }
}
