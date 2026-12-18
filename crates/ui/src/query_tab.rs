//! One editor tab: its SQL, its query and its result grid.

use std::sync::Arc;
use std::time::{Duration, Instant};

use castordb_core::engine::QueryId;
use castordb_core::Page;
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
        }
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
                let more = if self.grid.is_loading() {
                    " (loading more…)"
                } else if self.grid.has_more() {
                    " (more available)"
                } else {
                    ""
                };
                let affected = match rows_affected {
                    Some(n) if *n > 0 => format!(" · {n} rows affected"),
                    _ => String::new(),
                };
                format!(
                    "{rows} rows{more}{affected} · first page in {} ms",
                    elapsed.as_millis()
                )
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
            button(text("Copy cell").size(13))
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

/// The run shortcuts work inside the editor too; every other key keeps its
/// default editing behaviour.
fn editor_key_binding(key_press: KeyPress) -> Option<Binding<Message>> {
    match run_shortcut(&key_press.key, key_press.modifiers) {
        Some(scope) => Some(Binding::Custom(Message::Run(scope))),
        None => Binding::from_key_press(key_press),
    }
}
