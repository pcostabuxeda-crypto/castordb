//! One editor tab: its SQL, its query and its result grid.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::design::{self as ui, Icon};
use castordb_core::engine::QueryId;
use castordb_core::{DriverKind, ExportFormat, Page, TableRef};
use iced::keyboard::{key::Named, Key};
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::text_editor::{self, Binding, KeyPress};
use iced::widget::{button, column, container, row, space, text, text_editor as editor_widget};
use iced::{Center, Element, Fill, Font, Task};

use crate::app::{file_shortcut, run_shortcut, Message};
use crate::completion::{self, Menu};
use crate::editor::RunScope;
use crate::filters::{Action, Filters};
use crate::formatting;
use crate::grid::{CopyFormat, ResultGrid};
use crate::highlighter::{self, SqlHighlighter};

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

/// What the **Export** button writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportChoice {
    File(ExportFormat),
    /// `INSERT` statements for this engine, not necessarily the connected one.
    Insert(DriverKind),
}

impl ExportChoice {
    const ALL: &'static [Self] = &[
        Self::File(ExportFormat::Csv),
        Self::File(ExportFormat::Json),
        Self::File(ExportFormat::JsonLines),
        Self::File(ExportFormat::Xlsx),
        Self::File(ExportFormat::Parquet),
        Self::Insert(DriverKind::Sqlite),
        Self::Insert(DriverKind::DuckDb),
        Self::Insert(DriverKind::Postgres),
        Self::Insert(DriverKind::MySql),
        Self::Insert(DriverKind::SqlServer),
        Self::Insert(DriverKind::ClickHouse),
        Self::Insert(DriverKind::Oracle),
        Self::Insert(DriverKind::LibSql),
    ];

    pub fn extension(self) -> &'static str {
        match self {
            Self::File(format) => format.extension(),
            Self::Insert(_) => "sql",
        }
    }
}

impl std::fmt::Display for ExportChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(format) => format.fmt(f),
            Self::Insert(kind) => write!(f, "INSERT {kind}"),
        }
    }
}

/// Results of a script that get a tab; the rest are only counted.
const MAX_RESULTS: usize = 50;

/// A result of a script while another one is on screen.
#[derive(Default)]
struct Hidden {
    grid: ResultGrid,
    filters: Filters,
    cut: bool,
}

pub struct QueryTab {
    /// Stable identity: unlike its index, it survives other tabs closing.
    pub number: u32,
    pub title: String,
    /// The `.sql` file the editor was opened from or saved to.
    pub file: Option<PathBuf>,
    /// Editor text as last opened or saved, to tell whether it changed since.
    pub(crate) saved_text: String,
    /// The file used CRLF line endings; saving keeps them.
    crlf: bool,
    /// The editor has changes that are not in `file` (or, without a file, any text).
    pub dirty: bool,
    pub editor: text_editor::Content,
    pub undo: crate::editor::Undo,
    pub completion: Option<Menu>,
    pub grid: ResultGrid,
    pub chart: Option<crate::chart::Chart>,
    pub plan: Option<crate::plan::Plan>,
    pub filters: Filters,
    /// The result on screen has more rows than the ones kept.
    pub cut: bool,
    /// The results of the script. The place of the one on screen is empty:
    /// `grid`, `filters` and `cut` have it.
    results: Vec<Hidden>,
    shown: usize,
    /// The script stopped at an error, which has the last tab.
    broken: bool,
    /// Results without a tab.
    dropped: usize,
    /// The query whose results the grid shows, if any.
    pub query: Option<QueryId>,
    /// The script that is running creates, changes or drops tables.
    pub changes_tables: bool,
    pub status: QueryStatus,
    /// Rows written so far while an export runs.
    pub exporting: Option<u64>,
    /// The result being exported has more rows than the ones kept.
    pub export_cut: bool,
    pub export_format: ExportChoice,
    /// Set when the tab was opened by clicking a table, so clicking the same
    /// table again reuses it.
    pub preview_of: Option<TableRef>,
    /// The find and replace bar, while it is open.
    pub find: Option<crate::find::Find>,
}

impl QueryTab {
    pub fn new(number: u32) -> Self {
        Self {
            number,
            title: format!("Query {number}"),
            file: None,
            saved_text: String::new(),
            crlf: false,
            dirty: false,
            editor: text_editor::Content::new(),
            undo: Default::default(),
            completion: None,
            grid: ResultGrid::default(),
            chart: None,
            plan: None,
            filters: Filters::default(),
            cut: false,
            results: Vec::new(),
            shown: 0,
            broken: false,
            dropped: 0,
            query: None,
            changes_tables: false,
            status: QueryStatus::Idle,
            exporting: None,
            export_cut: false,
            export_format: ExportChoice::File(ExportFormat::Csv),
            preview_of: None,
            find: None,
        }
    }

    /// Nothing typed and nothing run: can be reused instead of opening a tab.
    pub fn is_blank(&self) -> bool {
        self.file.is_none() && self.query.is_none() && self.editor.text().trim().is_empty()
    }

    /// Call after the user edits the editor text.
    pub fn refresh_dirty(&mut self) {
        self.dirty = self.editor.text() != self.saved_text;
    }

    /// Replaces the editor with the contents of a `.sql` file.
    pub fn load_file(&mut self, path: PathBuf, contents: &str) {
        self.plan = None;
        self.editor = text_editor::Content::with_text(contents);
        self.undo = Default::default();
        self.saved_text = self.editor.text();
        self.crlf = contents.contains("\r\n");
        self.dirty = false;
        self.preview_of = None;
        self.title = file_title(&path);
        self.file = Some(path);
    }

    /// The bytes to write when saving: the editor text, with the file's line endings.
    pub fn file_contents(&self) -> String {
        let text = self.editor.text();
        if self.crlf {
            text.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            text
        }
    }

    /// Records that `text` (the editor text when saving started) is now in `path`.
    pub fn mark_saved(&mut self, path: PathBuf, text: String) {
        // A saved query belongs to its file. Opening the table again must
        // never reuse this tab or silently replace its SQL.
        self.detach_preview();
        self.title = file_title(&path);
        self.file = Some(path);
        self.saved_text = text;
        self.refresh_dirty();
    }

    /// Once the editor or connection changes the old results are a snapshot.
    pub fn detach_preview(&mut self) {
        if self.preview_of.take().is_some() {
            self.filters = Filters {
                columns: Arc::clone(self.grid.columns()),
                ..Filters::default()
            };
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.status, QueryStatus::Running { .. }) || self.grid.is_loading()
    }

    /// Switches the tab to query `id`, which has just been sent.
    pub fn start(&mut self, id: QueryId) -> Task<Message> {
        self.plan = None;
        self.chart = None;
        self.exporting = None;
        self.cut = false;
        self.results.clear();
        self.shown = 0;
        self.broken = false;
        self.dropped = 0;
        self.query = Some(id);
        self.status = QueryStatus::Running {
            started: Instant::now(),
        };
        self.grid.reset()
    }

    pub fn on_page(&mut self, page: Arc<Page>) {
        // The engine keeps no reference, so this normally moves without copying.
        let page = Arc::try_unwrap(page).unwrap_or_else(|shared| (*shared).clone());
        let running = page.complete && !page.done;
        match self.status {
            QueryStatus::Running { started } if !running => {
                self.status = QueryStatus::Ready {
                    elapsed: started.elapsed(),
                    rows_affected: None,
                };
            }
            // The script goes on after the last rows of this result.
            QueryStatus::Ready { .. } if running => {
                self.status = QueryStatus::Running {
                    started: Instant::now(),
                };
            }
            _ => {}
        }
        if let (true, Some(affected), QueryStatus::Ready { rows_affected, .. }) =
            (page.done, page.rows_affected, &mut self.status)
        {
            *rows_affected = Some(affected);
        }
        if page.result >= MAX_RESULTS {
            self.dropped = self.dropped.max(page.result + 1 - MAX_RESULTS);
            return;
        }
        if page.result >= self.results.len() {
            self.results.resize_with(page.result + 1, Hidden::default);
        }
        let (grid, filters, cut) = if page.result == self.shown {
            (&mut self.grid, &mut self.filters, &mut self.cut)
        } else {
            let hidden = &mut self.results[page.result];
            (&mut hidden.grid, &mut hidden.filters, &mut hidden.cut)
        };
        *cut |= page.cut;
        if !page.columns.is_empty() {
            filters.columns = Arc::clone(&page.columns);
        }
        grid.append(page);
    }

    /// Puts another result of the script on screen.
    pub fn show_result(&mut self, index: usize) {
        if index == self.shown || index >= self.results.len() {
            return;
        }
        self.swap_shown();
        self.shown = index;
        self.swap_shown();
    }

    /// Moves the result on screen to its place in `results`, or back.
    fn swap_shown(&mut self) {
        let hidden = &mut self.results[self.shown];
        std::mem::swap(&mut self.grid, &mut hidden.grid);
        std::mem::swap(&mut self.filters, &mut hidden.filters);
        std::mem::swap(&mut self.cut, &mut hidden.cut);
    }

    /// The query was closed or read by an export: no result can load more rows.
    pub fn close_results(&mut self) {
        self.grid.mark_complete();
        for hidden in &mut self.results {
            hidden.grid.mark_complete();
        }
    }

    /// The error of a script gets a tab after the results that came before it.
    fn show_error(&mut self) {
        if self.results.iter().enumerate().any(|(index, hidden)| {
            let grid = if index == self.shown {
                &self.grid
            } else {
                &hidden.grid
            };
            !grid.is_complete()
        }) || self.results.is_empty()
        {
            return;
        }
        self.results.push(Hidden::default());
        self.broken = true;
        self.show_result(self.results.len() - 1);
    }

    /// The tabs of a script with several results.
    fn result_tabs(&self) -> Option<Element<'_, Message>> {
        if self.results.len() < 2 {
            return None;
        }
        let mut tabs = row![].spacing(4).align_y(Center);
        for (index, hidden) in self.results.iter().enumerate() {
            let shown = index == self.shown;
            let (grid, cut) = if shown {
                (&self.grid, self.cut)
            } else {
                (&hidden.grid, hidden.cut)
            };
            let error = self.broken && index + 1 == self.results.len();
            let label = if error {
                String::from("Error")
            } else {
                let more = if cut || grid.has_more() { "+" } else { "" };
                let rows = grid.row_count();
                format!(
                    "Result {} · {rows}{more} {}",
                    index + 1,
                    plural(rows as u64, "row")
                )
            };
            tabs = tabs.push(
                button(
                    text(label)
                        .size(12)
                        .color_maybe(error.then_some(ui::RED.get()))
                        .wrapping(text::Wrapping::None),
                )
                .padding([5, 10])
                .style(if shown { ui::selected } else { ui::quiet })
                .on_press(Message::ShowResult(index)),
            );
        }
        if self.dropped > 0 {
            let note = format!("{} more not shown", self.dropped);
            tabs = tabs.push(text(note).size(12).color(ui::MUTED));
        }
        let bar = Direction::Horizontal(Scrollbar::new().width(3).scroller_width(3));
        Some(
            container(iced::widget::scrollable(tabs.padding([5, 14])).direction(bar))
                .width(Fill)
                .style(ui::surface(ui::PANEL))
                .into(),
        )
    }

    pub fn on_failed(&mut self, error: String) {
        self.grid.stop_loading();
        self.show_error();
        self.status = QueryStatus::Failed(error);
    }

    pub fn on_cancelled(&mut self) {
        // The engine closed the result: asking it for more rows gets no answer.
        self.close_results();
        self.status = QueryStatus::Cancelled;
    }

    pub fn status_text(&self) -> String {
        if let Some(plan) = &self.plan {
            return match &plan.result {
                None => "Requesting query plan…",
                Some(Ok(_)) => "Estimated plan · SQL not executed",
                Some(Err(_)) => "Could not explain query",
            }
            .into();
        }
        match &self.status {
            QueryStatus::Idle => String::from("Ready"),
            QueryStatus::Running { .. } => String::from("Running…"),
            QueryStatus::Ready {
                elapsed,
                rows_affected,
            } => {
                let rows = self.grid.row_count();
                let time = format_duration(*elapsed);
                if self.preview_of.is_none()
                    && (self.filters.active.filtered() || self.filters.active.sort.is_some())
                {
                    let more = if self.grid.has_more() {
                        " · more available"
                    } else {
                        ""
                    };
                    return format!(
                        "{} of {rows} loaded rows{more} · Export uses original query",
                        self.grid.visible_count()
                    );
                }
                let has_result_set = !self.grid.columns().is_empty();
                if self.cut {
                    format!(
                        "Only the first {rows} rows are kept. Run this statement alone to see them all · {time}"
                    )
                } else if self.grid.is_loading() {
                    format!("{rows} rows loaded, loading more… · first page in {time}")
                } else if self.grid.has_more() {
                    format!("{rows} rows loaded, more available (scroll down) · first page in {time}")
                } else if !has_result_set && self.results.len() < 2 {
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
    /// `format` holds the formatter options while their strip is open.
    pub fn view(
        &self,
        connected: bool,
        expanded: bool,
        read_only: bool,
        format: Option<castordb_core::format::FormatOptions>,
    ) -> Element<'_, Message> {
        if let Some(chart) = &self.chart {
            return chart.view();
        }
        // shortcut: rescans the script on every redraw; cache the matches if scripts get huge.
        let mut search = highlighter::Search::default();
        let find_bar = self.find.as_ref().map(|find| {
            let text = self.editor.text();
            let found = find.found(&text);
            let selected = crate::editor::selection_range(&self.editor);
            let current = found.iter().position(|range| *range == selected);
            search = highlighter::Search {
                query: find.query.clone(),
                case_sensitive: find.case_sensitive,
                whole_word: find.whole_word,
                scope: find.scope.as_ref().map(|scope| {
                    let at = |offset| crate::editor::position_at(&self.editor, offset);
                    let (start, end) = (at(scope.start), at(scope.end));
                    ((start.line, start.column), (end.line, end.column))
                }),
                current: current.map(|index| {
                    let start = crate::editor::position_at(&self.editor, found[index].start);
                    (start.line, start.column)
                }),
            };
            crate::find::view(find, current, found.len())
        });
        let sql_editor = ui::whole_rows([14, 18], 15.0 * 1.55, move |padding| {
            editor_widget(&self.editor)
                .id("sql-editor")
                .placeholder("Write a SQL query…")
                .on_action(Message::EditorAction)
                .font(Font::MONOSPACE)
                .padding(padding)
                .size(15)
                .line_height(iced::widget::text::LineHeight::Relative(1.55))
                .style(|_, _| text_editor::Style {
                    background: ui::BASE.into(),
                    border: Default::default(),
                    placeholder: ui::MUTED.get(),
                    value: ui::TEXT.get(),
                    selection: ui::SELECTION.get(),
                })
                .height(Fill)
                .key_binding(|key| editor_key_binding(key, self.completion.as_ref()))
                .highlight_with::<SqlHighlighter>(search.clone(), highlighter::format)
                .into()
        })
        .height(if expanded {
            Fill
        } else {
            iced::Length::FillPortion(2)
        });

        let run = button(
            row![
                Icon::Play.draw(14.0, ui::BASE),
                text("Run").font(ui::BOLD).size(13)
            ]
            .spacing(6)
            .align_y(Center),
        )
        .padding([6, 12])
        .style(ui::primary)
        .on_press_maybe(connected.then_some(Message::Run(RunScope::Current)));
        let script = button(text("Run all").size(13))
            .style(ui::quiet)
            .padding([6, 10])
            .on_press_maybe(connected.then_some(Message::Run(RunScope::All)));
        let hint = if !connected {
            "Connect a database to run SQL"
        } else if cfg!(target_os = "macos") {
            "Cmd + Enter    /    F5"
        } else {
            "Ctrl + Enter    /    F5"
        };
        let explain = ui::action(Icon::Diagram, "Explain", Message::Plan(crate::plan::Action::Open)).style(
            if self.plan.is_some() {
                ui::selected
            } else {
                ui::quiet
            },
        );
        let mut toolbar = row![run, script].align_y(Center).spacing(6);
        if connected && !self.is_busy() && self.exporting.is_none() {
            toolbar = toolbar.push(explain);
        }
        if connected
            && !read_only
            && self.plan.is_none()
            && self.preview_of.is_some()
            && self.exporting.is_none()
            && matches!(self.status, QueryStatus::Ready { .. })
            && !expanded
        {
            toolbar = toolbar.push(
                ui::action(
                    Icon::Edit,
                    "Edit data",
                    Message::Edit(crate::editing::Action::Start),
                )
                .style(ui::secondary),
            );
        }
        if self.is_busy() {
            toolbar = toolbar.push(ui::action(Icon::Stop, "Cancel", Message::Cancel).style(ui::danger));
        }
        let toggle = if expanded {
            (Icon::Shrink, "Show results")
        } else {
            (Icon::Expand, "Expand editor")
        };
        let options = button(Icon::Settings.draw(16.0, if format.is_some() { ui::ACCENT } else { ui::SOFT }))
            .padding(5)
            .style(if format.is_some() { ui::selected } else { ui::quiet })
            .on_press(formatting::msg(formatting::Action::ToggleOptions));
        let toolbar = toolbar
            .push(space().width(Fill))
            .push(text(hint).size(12).color(ui::MUTED))
            .push(
                ui::action(Icon::Format, "Format", formatting::msg(formatting::Action::Run)).padding([6, 10]),
            )
            .push(options)
            .push(ui::tool(toggle.0, toggle.1, Message::ToggleEditor));
        let mut layout = column![container(toolbar).padding([9, 14]).width(Fill)];
        if let Some(options) = format {
            layout = layout.push(formatting::options(options));
        }
        if let Some(bar) = find_bar {
            layout = layout.push(bar);
        }
        let mut layout = layout.push(sql_editor).height(Fill);
        if expanded {
            return completion::overlay(layout.into(), self.completion.as_ref());
        }
        if let Some(plan) = &self.plan {
            layout = layout.push(
                container(plan.view())
                    .height(iced::Length::FillPortion(3))
                    .width(Fill),
            );
            return completion::overlay(layout.into(), self.completion.as_ref());
        }

        let has_results = !self.grid.columns().is_empty();
        let tabs = self.result_tabs();
        let mut results = row![Icon::Table.draw(16.0, ui::ACCENT), ui::heading("RESULTS")]
            .spacing(8)
            .align_y(Center);
        if let QueryStatus::Ready { elapsed, .. } = self.status {
            results = results
                .push(Icon::Clock.draw(14.0, ui::MUTED))
                .push(text(format_duration(elapsed)).size(12).color(ui::MUTED));
        }
        if !self.filters.columns.is_empty() {
            let active = self.filters.active.filtered() || self.filters.active.sort.is_some();
            let toggle = if self.filters.open {
                Action::Close
            } else {
                Action::Open
            };
            results = results.push(
                iced::widget::tooltip(
                    button(Icon::Filter.draw(16.0, if active { ui::ACCENT } else { ui::SOFT }))
                        .padding(6)
                        .style(if active || self.filters.open {
                            ui::selected
                        } else {
                            ui::quiet
                        })
                        .on_press(Message::Filter(toggle)),
                    text("Search & filter").size(12),
                    iced::widget::tooltip::Position::Bottom,
                )
                .style(ui::frame(ui::RAISED, ui::LINE))
                .padding(6),
            );
        }
        if self.grid.visible_count() > 0 && !self.is_busy() {
            results = results.push(
                ui::action(Icon::Chart, "Chart", Message::Chart(crate::chart::Action::Open))
                    .style(ui::secondary),
            );
        }
        results = results.push(space().width(Fill));
        if has_results {
            if self.grid.has_more() && !self.grid.is_loading() {
                results = results.push(ui::action(Icon::More, "Load more", Message::LoadMore));
            }
            let hidden = self.grid.hidden_columns();
            if hidden > 0 {
                let label = format!("Show {hidden} hidden");
                results = results.push(
                    iced::widget::button(
                        iced::widget::row![Icon::Columns.draw(15.0, ui::SOFT), text(label).size(13)]
                            .spacing(7)
                            .align_y(Center),
                    )
                    .padding([6, 9])
                    .style(ui::quiet)
                    .on_press(Message::Grid(crate::grid::GridAction::ShowAll)),
                );
            }
            if self.grid.layout_customized() {
                results = results.push(ui::tool(
                    Icon::Refresh,
                    "Restore original column layout",
                    Message::Grid(crate::grid::GridAction::ResetLayout),
                ));
            }
            results = results
                .push(ui::tool(Icon::Copy, "Copy selection", Message::CopyCell))
                .push(
                    ui::pick_list(&CopyFormat::ALL[..], None::<CopyFormat>, Message::CopyRowAs)
                        .placeholder("Copy row as")
                        .text_size(12),
                )
                .push(ui::tool(
                    Icon::Inspect,
                    "Toggle data inspector",
                    Message::ToggleInspector,
                ));
            if let Some(rows) = self.exporting {
                results = results
                    .push(text(format!("Exporting… {rows} rows")).size(13).color(ui::MUTED))
                    .push(ui::action(Icon::Stop, "Cancel", Message::CancelExport).style(ui::secondary));
            } else {
                results = results
                    .push(
                        ui::pick_list(
                            ExportChoice::ALL,
                            Some(self.export_format),
                            Message::ExportFormatPicked,
                        )
                        .text_size(12),
                    )
                    .push(ui::action(Icon::Download, "Export", Message::Export).style(ui::secondary));
            }
        }
        let display = if has_results {
            self.grid.view(self.filters.active.sort)
        } else {
            let (title, hint) = match &self.status {
                QueryStatus::Idle if connected => (
                    "Ready for a query",
                    "Select a table in the explorer or run a SQL statement.",
                ),
                QueryStatus::Idle => (
                    "No active connection",
                    "Open a database from the sidebar or the Home tab.",
                ),
                QueryStatus::Running { .. } => ("Running query…", "Press Esc to cancel."),
                QueryStatus::Ready { .. } if self.results.len() > 1 => {
                    ("No rows", "This query found nothing.")
                }
                QueryStatus::Ready { .. } => ("Statement completed", "See the status bar for affected rows."),
                QueryStatus::Failed(error) => ("Query failed", error.as_str()),
                QueryStatus::Cancelled => ("Query cancelled", ""),
            };
            let failed = matches!(self.status, QueryStatus::Failed(_));
            let message = column![
                Icon::Table.draw(30.0, ui::MUTED),
                text(title)
                    .size(16)
                    .font(ui::BOLD)
                    .color(if failed { ui::RED } else { ui::TEXT }),
                text(hint).size(13).color(ui::MUTED).center()
            ]
            .align_x(Center)
            .spacing(9);
            container(iced::widget::scrollable(
                container(message).padding(15).center_x(Fill),
            ))
            .center(Fill)
            .into()
        };
        layout = layout.push(ui::divider());
        if let Some(tabs) = tabs {
            layout = layout.push(tabs).push(ui::divider());
        }
        layout = layout
            .push(
                container(results)
                    .width(Fill)
                    .height(44)
                    .align_y(Center)
                    .padding([0, 14])
                    .style(ui::surface(ui::PANEL)),
            )
            .push(ui::divider());
        if self.filters.open {
            layout = layout
                .push(self.filters.view(self.preview_of.is_some()))
                .push(ui::divider());
        }
        layout = layout.push(
            container(display)
                .height(iced::Length::FillPortion(3))
                .width(Fill),
        );
        completion::overlay(layout.into(), self.completion.as_ref())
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
fn editor_key_binding(key_press: KeyPress, menu: Option<&Menu>) -> Option<Binding<Message>> {
    if let Some(message) = crate::app::palette_shortcut(&key_press.key, key_press.modifiers) {
        return Some(Binding::Custom(message));
    }
    if let Some(action) = crate::editor::LineAction::shortcut(&key_press) {
        return Some(Binding::Custom(Message::Lines(action)));
    }
    if let Some(action) = completion::shortcut(&key_press, menu) {
        return Some(Binding::Custom(Message::Complete(action)));
    }
    if let Some(message) = file_shortcut(&key_press.key, key_press.modifiers) {
        return Some(Binding::Custom(message));
    }
    if formatting::shortcut(&key_press.key, key_press.physical_key, key_press.modifiers) {
        return Some(Binding::Custom(formatting::msg(formatting::Action::Run)));
    }
    if crate::find::shortcut(&key_press.key, key_press.physical_key, key_press.modifiers) {
        return Some(Binding::Custom(crate::find::msg(crate::find::Action::Open)));
    }
    if let Some(message) = history_shortcut(&key_press.key, key_press.modifiers) {
        return Some(Binding::Custom(message));
    }
    // Tab goes from field to field, but must not leave the SQL being written.
    if matches!(key_press.key.as_ref(), Key::Named(Named::Tab))
        && matches!(key_press.status, text_editor::Status::Focused { .. })
    {
        return Some(Binding::Sequence(Vec::new()));
    }
    match run_shortcut(&key_press.key, key_press.modifiers) {
        Some(scope) => Some(Binding::Custom(Message::Run(scope))),
        None => Binding::from_key_press(key_press),
    }
}

/// Ctrl/Cmd+Z undoes; Ctrl/Cmd+Shift+Z and Ctrl+Y redo.
fn history_shortcut(key: &iced::keyboard::Key, modifiers: iced::keyboard::Modifiers) -> Option<Message> {
    let iced::keyboard::Key::Character(character) = key.as_ref() else {
        return None;
    };
    if !modifiers.command() || modifiers.alt() {
        return None;
    }
    match character.to_ascii_lowercase().as_str() {
        "z" if modifiers.shift() => Some(Message::Redo),
        "z" => Some(Message::Undo),
        "y" if !modifiers.shift() => Some(Message::Redo),
        _ => None,
    }
}

fn file_title(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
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
                ..castordb_core::Page::default()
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
                ..castordb_core::Page::default()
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
                ..castordb_core::Page::default()
            },
        );
        assert_eq!(
            tab.status_text(),
            "500 rows loaded, more available (scroll down) · first page in 42 ms"
        );
    }

    #[test]
    fn a_script_shows_every_result() {
        let page = |result, rows: usize| Page {
            columns: Arc::from(vec![ColumnMeta {
                name: format!("c{result}"),
                type_name: "INTEGER".into(),
            }]),
            rows: vec![vec![Value::Int(result as i64)]; rows],
            result,
            complete: true,
            ..Page::default()
        };
        let mut tab = QueryTab::new(1);
        let _ = tab.start(7);
        tab.on_page(Arc::new(Page {
            cut: true,
            ..page(0, 3)
        }));
        // The rows are on screen while the next statement runs.
        assert!(tab.is_busy() && tab.grid.row_count() == 3 && tab.result_tabs().is_none());
        tab.on_page(Arc::new(Page {
            complete: false,
            ..page(1, 5)
        }));
        assert!(!tab.is_busy() && tab.grid.row_count() == 3 && tab.result_tabs().is_some());
        assert!(tab.status_text().starts_with("Only the first 3 rows are kept."));

        tab.show_result(1);
        assert!(tab.grid.row_count() == 5 && tab.grid.has_more() && !tab.cut);
        assert_eq!(tab.filters.columns[0].name, "c1");
        // The rest of this result, and the script goes on.
        tab.on_page(Arc::new(page(1, 2)));
        assert!(tab.is_busy() && tab.grid.row_count() == 7);
        tab.show_result(0);
        assert!(tab.cut && tab.filters.columns[0].name == "c0");

        tab.on_failed("no such table".into());
        assert!(tab.broken && tab.grid.columns().is_empty());
        assert_eq!((tab.results.len(), tab.shown), (3, 2));
        tab.show_result(1);
        assert_eq!(tab.grid.row_count(), 7);

        let _ = tab.start(8);
        for result in 0..MAX_RESULTS + 2 {
            tab.on_page(Arc::new(page(result, 1)));
        }
        assert_eq!((tab.results.len(), tab.dropped, tab.shown), (MAX_RESULTS, 2, 0));
        tab.on_cancelled();
        assert!(!tab.is_busy());
    }

    #[test]
    fn undo_and_redo_shortcuts() {
        use iced::keyboard::{Key, Modifiers};
        let press = |c: &str, modifiers| history_shortcut(&Key::Character(c.into()), modifiers);
        assert!(matches!(press("z", Modifiers::COMMAND), Some(Message::Undo)));
        assert!(matches!(
            press("Z", Modifiers::COMMAND | Modifiers::SHIFT),
            Some(Message::Redo)
        ));
        assert!(matches!(press("y", Modifiers::COMMAND), Some(Message::Redo)));
        assert!(press("z", Modifiers::empty()).is_none());
        assert!(press("z", Modifiers::COMMAND | Modifiers::ALT).is_none());
    }

    #[test]
    fn durations_are_readable() {
        assert_eq!(format_duration(Duration::from_millis(850)), "850 ms");
        assert_eq!(format_duration(Duration::from_millis(1250)), "1.25 s");
    }
}
