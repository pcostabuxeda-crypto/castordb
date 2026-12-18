//! One editor tab: its SQL, its query and its result grid.

use std::sync::Arc;
use std::time::{Duration, Instant};

use castordb_core::engine::QueryId;
use castordb_core::{Page, TableRef};
use iced::widget::text_editor::{self, Binding, KeyPress};
use iced::widget::{button, column, row, rule, space, text, text_editor as editor_widget};
use iced::{Element, Font, Task};

use crate::app::{run_shortcut, Message};
use crate::editor::RunScope;
use crate::grid::ResultGrid;
use crate::highlighter::{self, SqlHighlighter};

const EDITOR_HEIGHT: f32 = 190.0;

#[derive(Debug, Clone)]
pub enum QueryStatus {
    Idle,
    Running {
        started: Instant,
    },
    Ready {
        elapsed: Duration,
        rows_affected: Option<u64>,
    },
    Failed(String),
    Cancelled,
}

pub struct QueryTab {
    pub title: String,
    pub editor: text_editor::Content,
    pub grid: ResultGrid,
    /// The query whose results the grid shows, if any.
    pub query: Option<QueryId>,
    pub status: QueryStatus,
    pub exporting: bool,
    /// Set when the tab was opened by clicking a table, so clicking the same
    /// table again reuses it.
    pub preview_of: Option<TableRef>,
}

impl QueryTab {
    pub fn new(number: u32) -> Self {
        Self {
            title: format!("Query {number}"),
            editor: text_editor::Content::new(),
            grid: ResultGrid::default(),
            query: None,
            status: QueryStatus::Idle,
            exporting: false,
            preview_of: None,
        }
    }

    /// Nothing typed and nothing run: can be reused instead of opening a tab.
    pub fn is_blank(&self) -> bool {
        self.query.is_none() && self.editor.text().trim().is_empty()
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.status, QueryStatus::Running { .. }) || self.grid.is_loading()
    }

    /// Switches the tab to query `id`, which has just been sent.
    pub fn start(&mut self, id: QueryId) -> Task<Message> {
        self.query = Some(id);
        self.status = QueryStatus::Running {
            started: Instant::now(),
        };
        self.grid.reset()
    }

    pub fn on_page(&mut self, page: Arc<Page>) {
        // The engine keeps no reference, so this normally moves without copying.
        let page = Arc::try_unwrap(page).unwrap_or_else(|shared| (*shared).clone());
        if let QueryStatus::Running { started } = self.status {
            self.status = QueryStatus::Ready {
                elapsed: started.elapsed(),
                rows_affected: None,
            };
        }
        if let (true, Some(affected), QueryStatus::Ready { rows_affected, .. }) =
            (page.done, page.rows_affected, &mut self.status)
        {
            *rows_affected = Some(affected);
        }
        self.grid.append(page);
    }

    pub fn on_failed(&mut self, error: String) {
        self.grid.stop_loading();
        self.status = QueryStatus::Failed(error);
    }

    pub fn on_cancelled(&mut self) {
        self.grid.stop_loading();
        self.status = QueryStatus::Cancelled;
    }

    pub fn status_text(&self) -> String {
        match &self.status {
            QueryStatus::Idle => String::from("Ready"),
            QueryStatus::Running { .. } => String::from("Running…"),
            QueryStatus::Ready {
                elapsed,
                rows_affected,
            } => {
                let rows = self.grid.row_count();
                let time = format_duration(*elapsed);
                let has_result_set = !self.grid.columns().is_empty();
                if self.grid.is_loading() {
                    format!("{rows} rows loaded, loading more… · first page in {time}")
                } else if self.grid.has_more() {
                    format!("{rows} rows loaded, more available (scroll down) · first page in {time}")
                } else if !has_result_set {
                    // DML or DDL: no rows to show, report what changed.
                    let affected = rows_affected.unwrap_or(0);
                    format!("{affected} {} affected · {time}", plural(affected, "row"))
                } else {
                    format!("{rows} {} · {time}", plural(rows as u64, "row"))
                }
            }
            QueryStatus::Failed(error) => format!("Error: {error}"),
            QueryStatus::Cancelled => String::from("Cancelled"),
        }
    }

    /// Editor, toolbar and result grid of this tab.
    pub fn view(&self, engine_ready: bool) -> Element<'_, Message> {
        let sql_editor = editor_widget(&self.editor)
            .placeholder(
                "SELECT * FROM …   Ctrl+Enter: run statement or selection · F5: run all · Esc: cancel",
            )
            .on_action(Message::EditorAction)
            .font(Font::MONOSPACE)
            .size(14)
            .height(EDITOR_HEIGHT)
            .key_binding(editor_key_binding)
            .highlight_with::<SqlHighlighter>((), highlighter::format);

        let has_results = !self.grid.columns().is_empty();
        let toolbar = row![
            button(text("Run").size(13))
                .on_press_maybe(engine_ready.then_some(Message::Run(RunScope::Current))),
            button(text("Run all").size(13))
                .style(button::secondary)
                .on_press_maybe(engine_ready.then_some(Message::Run(RunScope::All))),
            button(text("Cancel").size(13))
                .style(button::danger)
                .on_press_maybe(self.is_busy().then_some(Message::Cancel)),
            space().width(16),
            button(text("Copy").size(13))
                .style(button::secondary)
                .on_press(Message::CopyCell),
            button(text("Export CSV").size(13))
                .style(button::secondary)
                .on_press_maybe((has_results && !self.exporting).then_some(Message::ExportCsv)),
            button(text("Load more").size(13))
                .style(button::secondary)
                .on_press_maybe(
                    (self.grid.has_more() && !self.grid.is_loading()).then_some(Message::LoadMore),
                ),
        ]
        .spacing(6);

        column![sql_editor, toolbar, rule::horizontal(1), self.grid.view()]
            .spacing(6)
            .into()
    }
}

/// `850 ms` below a second, `1.25 s` above.
fn format_duration(duration: Duration) -> String {
    let millis = duration.as_millis();
    if millis < 1000 {
        format!("{millis} ms")
    } else {
        format!("{:.2} s", duration.as_secs_f64())
    }
}

fn plural(count: u64, word: &str) -> String {
    if count == 1 {
        word.to_owned()
    } else {
        format!("{word}s")
    }
}

/// The run shortcuts work inside the editor too; every other key keeps its
/// default editing behaviour.
fn editor_key_binding(key_press: KeyPress) -> Option<Binding<Message>> {
    match run_shortcut(&key_press.key, key_press.modifiers) {
        Some(scope) => Some(Binding::Custom(Message::Run(scope))),
        None => Binding::from_key_press(key_press),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use castordb_core::{ColumnMeta, Value};

    fn ready(tab: &mut QueryTab, page: Page) {
        tab.status = QueryStatus::Running {
            started: Instant::now(),
        };
        tab.on_page(Arc::new(page));
        if let QueryStatus::Ready { elapsed, .. } = &mut tab.status {
            *elapsed = Duration::from_millis(42);
        }
    }

    #[test]
    fn status_reports_rows_and_time() {
        let mut tab = QueryTab::new(1);
        let columns: Arc<[ColumnMeta]> = Arc::from(vec![ColumnMeta {
            name: "n".into(),
            type_name: "INTEGER".into(),
        }]);
        ready(
            &mut tab,
            Page {
                columns: Arc::clone(&columns),
                rows: vec![vec![Value::Int(1)], vec![Value::Int(2)]],
                done: true,
                rows_affected: Some(0),
            },
        );
        assert_eq!(tab.status_text(), "2 rows · 42 ms");

        let _ = tab.grid.reset();
        ready(
            &mut tab,
            Page {
                columns: Arc::from(Vec::new()),
                rows: Vec::new(),
                done: true,
                rows_affected: Some(1),
            },
        );
        assert_eq!(tab.status_text(), "1 row affected · 42 ms");

        let _ = tab.grid.reset();
        ready(
            &mut tab,
            Page {
                columns,
                rows: vec![vec![Value::Int(1)]; 500],
                done: false,
                rows_affected: None,
            },
        );
        assert_eq!(
            tab.status_text(),
            "500 rows loaded, more available (scroll down) · first page in 42 ms"
        );
    }

    #[test]
    fn durations_are_readable() {
        assert_eq!(format_duration(Duration::from_millis(850)), "850 ms");
        assert_eq!(format_duration(Duration::from_millis(1250)), "1.25 s");
    }
}
