//! Virtualised result grid.
//!
//! Rows have a fixed height, so the grid only builds widgets for the rows
//! inside the viewport (plus a small overscan) and replaces everything above
//! and below with two empty spacers of the right height. Rendering cost is
//! therefore independent of how many rows are loaded.

mod cells;
mod grip;
mod layout;
mod menu;
mod pointer;
mod stats;

use std::sync::Arc;

use castordb_core::browse::{Browse, Sort};
use castordb_core::schema::{Reference, Schema};
use castordb_core::{ColumnMeta, Page, Row as DataRow, TableRef};
use iced::alignment::Vertical;
use iced::font::{Style, Weight};
use iced::widget::operation::scroll_to;
use iced::widget::scrollable::{AbsoluteOffset, Direction, Scrollbar, Viewport};
use iced::widget::text::Wrapping;
use iced::widget::{column, container, mouse_area, space, stack, text, Column, Id, Row, Scrollable};
use iced::{keyboard, Border, Element, Fill, Font, Point, Size, Task};

use crate::app::Message;
use crate::design as ui;
use crate::editing::{self, Editing, Target};
use crate::filters;
use crate::inspector::Inspector;
use crate::profiling::Profile;
use cells::Block;
use layout::ColumnLayout;

const ROW_HEIGHT: f32 = 29.0;
const HEADER_HEIGHT: f32 = 45.0;
const ROW_NUMBER_WIDTH: f32 = 60.0;
const OVERSCAN_ROWS: usize = 8;
/// Characters shown per cell; the full value is still copied to the clipboard.
const PREVIEW_CHARS: usize = 120;
/// Start fetching the next page when fewer rows than this remain below the viewport.
const PREFETCH_ROWS: usize = 100;
const MIN_COLUMN_WIDTH: f32 = 96.0;
const MAX_COLUMN_WIDTH: f32 = 360.0;
const CHAR_WIDTH: f32 = 7.5;
const WIDTH_SAMPLE_ROWS: usize = 200;
/// Width of the line after the pinned columns.
const PIN_EDGE: f32 = 2.0;

const BOLD: Font = Font {
    weight: Weight::Bold,
    ..Font::DEFAULT
};

const ITALIC: Font = Font {
    style: Style::Italic,
    ..Font::DEFAULT
};

/// Quotes a field for tab-separated text if it contains a tab, a line break
/// or a quote (the convention spreadsheets use when pasting).
fn tsv_field(value: &str) -> String {
    if value.contains(['\t', '\n', '\r', '"']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

/// Formats for copying the selected row together with its column names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFormat {
    Json,
    Csv,
    Markdown,
    /// Written by the app, which knows the table and the engine.
    Insert,
}

impl CopyFormat {
    pub const ALL: [Self; 4] = [Self::Json, Self::Csv, Self::Markdown, Self::Insert];
}

impl std::fmt::Display for CopyFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Json => "JSON",
            Self::Csv => "CSV",
            Self::Markdown => "Markdown",
            Self::Insert => "INSERT",
        })
    }
}

/// One row with its column names: a JSON object, a CSV header and record, or
/// a Markdown table. NULL stays distinct from the text "NULL" and from "".
fn format_row(format: CopyFormat, columns: &[ColumnMeta], row: &DataRow) -> Option<String> {
    match format {
        CopyFormat::Json => castordb_core::export::json_object(columns, row).ok(),
        _ => format_rows(format, columns, std::slice::from_ref(row)),
    }
}

/// Rows with their column names: a JSON array of objects, a CSV header and
/// records, or a Markdown table.
fn format_rows(format: CopyFormat, columns: &[ColumnMeta], rows: &[DataRow]) -> Option<String> {
    let names = || columns.iter().map(|column| column.name.as_str());
    match format {
        CopyFormat::Json => {
            let objects = rows
                .iter()
                .map(|row| castordb_core::export::json_object(columns, row).ok())
                .collect::<Option<Vec<_>>>()?;
            Some(format!("[\n{}\n]", objects.join(",\n")))
        }
        CopyFormat::Csv => {
            let mut lines = vec![names().map(csv_text).collect::<Vec<_>>().join(",")];
            lines.extend(rows.iter().map(|row| {
                row.iter()
                    .map(|value| {
                        // Unquoted empty is NULL, quoted empty ("") is an empty string.
                        if value.is_null() {
                            String::new()
                        } else {
                            csv_text(&value.to_text())
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            }));
            Some(lines.join("\r\n"))
        }
        CopyFormat::Markdown => {
            let line = |cells: Vec<String>| format!("| {} |", cells.join(" | "));
            let mut lines = vec![
                line(names().map(markdown_text).collect()),
                line(columns.iter().map(|_| "---".to_owned()).collect()),
            ];
            lines.extend(rows.iter().map(|row| {
                line(
                    row.iter()
                        .map(|value| {
                            if value.is_null() {
                                "*NULL*".to_owned()
                            } else {
                                markdown_text(&value.to_text())
                            }
                        })
                        .collect(),
                )
            }));
            Some(lines.join("\n"))
        }
        CopyFormat::Insert => None,
    }
}

/// RFC 4180 quoting. Empty text is quoted too, so it never reads as NULL.
fn csv_text(value: &str) -> String {
    if value.is_empty() || value.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

/// Escapes a table cell: pipes and Markdown markup get a backslash (so text
/// can never look like the `*NULL*` marker) and line breaks become `<br>`.
pub(crate) fn markdown_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.replace("\r\n", "\n").chars() {
        match c {
            '\n' | '\r' => out.push_str("<br>"),
            '\\' | '|' | '*' | '_' | '`' | '<' => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

fn header_id() -> Id {
    Id::new("result-grid-header")
}

pub fn body_id() -> Id {
    Id::new("result-grid-body")
}

fn pinned_id() -> Id {
    Id::new("result-grid-pinned")
}

/// Where a right-click happened: a column header, a cell or a row number.
/// Rows are display positions, columns are source indices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuTarget {
    Header(usize),
    Cell { position: usize, column: usize },
    Row(usize),
}

/// Where a key takes the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    /// The first and last columns of the row.
    Home,
    End,
    /// The first and last cells loaded.
    First,
    Last,
}

#[derive(Debug, Clone)]
pub enum GridAction {
    /// A background calculation published its result. Only a redraw is needed.
    StatsReady,
    /// Keyboard modifiers held when a mouse button went down over the grid.
    Pressed(keyboard::Modifiers),
    /// A click on a cell, or on a row number when `column` is `None`.
    Click {
        position: usize,
        column: Option<usize>,
    },
    /// A key that moves the selection, or extends it from where it started.
    Step {
        step: Step,
        extend: bool,
    },
    /// The cell or header under a right-click, followed by `Menu`.
    Target(MenuTarget),
    Menu(Point),
    CloseMenu,
    /// A context menu entry: closes the menu, then runs the message.
    Choose(Box<Message>),
    HeaderPress(usize),
    HeaderHover(usize),
    HeaderRelease,
    HeaderLeave,
    PinnedScrolled(Viewport),
    Pin(usize, bool),
    Hide(usize),
    Show(usize),
    ShowAll,
    ResetLayout,
    Copy {
        headers: bool,
    },
    Profile,
    /// Opens the row a foreign key value points to.
    Follow(Reference),
}

impl From<GridAction> for Message {
    fn from(action: GridAction) -> Self {
        Message::Grid(action)
    }
}

#[derive(Debug)]
pub struct ResultGrid {
    columns: Arc<[ColumnMeta]>,
    widths: Vec<f32>,
    manual: Option<(Arc<[ColumnMeta]>, Vec<f32>)>,
    inspector: Option<Inspector>,
    /// Shared so that a CSV export can read the loaded rows without copying.
    rows: Arc<Vec<DataRow>>,
    local: Option<(Browse, Arc<Vec<usize>>)>,
    has_more: bool,
    /// False until the grid itself receives the last page. An export can
    /// drain the cursor without loading the remaining rows into the grid.
    complete: bool,
    loading: bool,
    scroll_x: f32,
    scroll_y: f32,
    viewport_height: f32,
    /// The active cell or row, shown in the inspector.
    selected: Option<Selection>,
    layout: ColumnLayout,
    /// The columns `layout` was made for; a re-run with the same columns keeps it.
    layout_columns: Arc<[ColumnMeta]>,
    /// Shift/Ctrl selections. Empty when only `selected` is selected.
    blocks: Vec<Block>,
    stats: Option<stats::SelectionStats>,
    /// Display position and column of the last plain or Ctrl click.
    anchor: Option<(usize, usize)>,
    modifiers: keyboard::Modifiers,
    /// Header being dragged and the header under the pointer (source columns).
    drag: Option<(usize, usize)>,
    target: Option<MenuTarget>,
    menu: Option<(MenuTarget, Point)>,
    /// Where the foreign keys of the cell under the open menu lead.
    references: Vec<Reference>,
}

/// What Ctrl/Cmd+C copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    Cell {
        row: usize,
        column: usize,
    },
    /// A whole row, selected by clicking its number.
    Row(usize),
}

impl Default for ResultGrid {
    fn default() -> Self {
        Self {
            columns: Arc::from(Vec::new()),
            widths: Vec::new(),
            manual: None,
            inspector: None,
            rows: Arc::new(Vec::new()),
            local: None,
            has_more: false,
            complete: false,
            loading: false,
            scroll_x: 0.0,
            scroll_y: 0.0,
            viewport_height: 600.0,
            selected: None,
            layout: ColumnLayout::new(0),
            layout_columns: Arc::from(Vec::new()),
            blocks: Vec::new(),
            stats: None,
            anchor: None,
            modifiers: keyboard::Modifiers::default(),
            drag: None,
            target: None,
            menu: None,
            references: Vec::new(),
        }
    }
}

impl ResultGrid {
    /// Clears the grid for a new query and scrolls back to the top-left corner.
    pub fn reset(&mut self) -> Task<Message> {
        *self = Self {
            viewport_height: self.viewport_height,
            manual: self.manual.take(),
            layout: std::mem::replace(&mut self.layout, ColumnLayout::new(0)),
            layout_columns: Arc::clone(&self.layout_columns),
            loading: true,
            ..Self::default()
        };
        Task::batch([
            scroll_to(body_id(), AbsoluteOffset { x: 0.0, y: 0.0 }),
            scroll_to(header_id(), AbsoluteOffset { x: 0.0, y: 0.0 }),
            scroll_to(pinned_id(), AbsoluteOffset { x: 0.0, y: 0.0 }),
        ])
    }

    pub fn append(&mut self, page: Page) {
        if self.columns.is_empty() && !page.columns.is_empty() {
            if self
                .manual
                .as_ref()
                .is_some_and(|(columns, _)| columns != &page.columns)
            {
                self.manual = None;
            }
            if self.layout_columns != page.columns {
                self.layout = ColumnLayout::new(page.columns.len());
                self.layout_columns = Arc::clone(&page.columns);
            }
            self.widths = column_widths(&page.columns, &page.rows);
            self.columns = page.columns;
        }
        if !page.rows.is_empty() {
            // Only clones while a background reader still holds the previous rows.
            Arc::make_mut(&mut self.rows).extend(page.rows);
            if let Some((view, indices)) = &mut self.local {
                *indices = Arc::new(filters::project(&self.rows, view));
                // New rows can land between selected ones in a sorted view.
                self.blocks.clear();
                self.anchor = None;
                self.refresh_single_stats();
            }
        }
        self.complete = page.complete || page.done;
        self.has_more = !self.complete;
        self.loading = false;
        // An open profile covers the newly loaded rows too.
        if self.inspector.as_ref().is_some_and(|i| i.profile.is_some()) {
            let profile = self.column_profile();
            if let Some(inspector) = &mut self.inspector {
                inspector.profile = profile;
            }
        }
    }

    pub fn apply_local(&mut self, view: &Browse) -> Task<Message> {
        self.local = (view.filtered() || view.sort.is_some())
            .then(|| (view.clone(), Arc::new(filters::project(&self.rows, view))));
        self.selected = None;
        self.stats = None;
        self.blocks.clear();
        self.anchor = None;
        self.menu = None;
        self.inspector = None;
        self.scroll_y = 0.0;
        self.restore_scroll()
    }

    pub fn visible_count(&self) -> usize {
        self.local
            .as_ref()
            .map_or(self.rows.len(), |(_, indices)| indices.len())
    }

    /// Rows in display order, including local filters, independent of scrolling.
    pub fn visible_rows(&self) -> impl Iterator<Item = &DataRow> {
        (0..self.visible_count()).map(|position| &self.rows[self.source_index(position)])
    }

    fn source_index(&self, position: usize) -> usize {
        self.local
            .as_ref()
            .map_or(position, |(_, indices)| indices[position])
    }

    pub fn stop_loading(&mut self) {
        self.loading = false;
    }

    /// Called when the query cursor was closed or consumed elsewhere (CSV export).
    pub fn mark_complete(&mut self) {
        self.has_more = false;
        self.loading = false;
    }

    /// Returns `true` if the caller should request the next page now.
    pub fn begin_fetch_if_needed(&mut self) -> bool {
        if !self.has_more || self.loading {
            return false;
        }
        let (_, last_visible) = self.visible_range();
        if self.visible_count().saturating_sub(last_visible) <= PREFETCH_ROWS {
            self.loading = true;
            true
        } else {
            false
        }
    }

    /// Explicit "load more" action.
    pub fn begin_fetch(&mut self) -> bool {
        if self.has_more && !self.loading {
            self.loading = true;
            true
        } else {
            false
        }
    }

    /// Scrolls the (shared) grid widgets back to this grid's position, used
    /// when switching tabs.
    pub fn restore_scroll(&self) -> Task<Message> {
        Task::batch([
            scroll_to(
                body_id(),
                AbsoluteOffset {
                    x: self.scroll_x,
                    y: self.scroll_y,
                },
            ),
            scroll_to(
                header_id(),
                AbsoluteOffset {
                    x: Some(self.scroll_x),
                    y: None,
                },
            ),
            scroll_to(
                pinned_id(),
                AbsoluteOffset {
                    x: None,
                    y: Some(self.scroll_y),
                },
            ),
        ])
    }

    /// Updates the virtual window and keeps the sticky header and the pinned
    /// columns aligned with the body.
    pub fn on_scroll(&mut self, viewport: Viewport) -> Task<Message> {
        let offset = viewport.absolute_offset();
        self.viewport_height = viewport.bounds().height;
        let mut tasks = Vec::new();
        if (offset.x - self.scroll_x).abs() > f32::EPSILON {
            self.scroll_x = offset.x;
            // Only the horizontal offset is synchronised; `None` leaves y alone.
            tasks.push(scroll_to(
                header_id(),
                AbsoluteOffset {
                    x: Some(offset.x),
                    y: None,
                },
            ));
        }
        if (offset.y - self.scroll_y).abs() > f32::EPSILON {
            self.scroll_y = offset.y;
            tasks.push(scroll_to(
                pinned_id(),
                AbsoluteOffset {
                    x: None,
                    y: Some(offset.y),
                },
            ));
        }
        Task::batch(tasks)
    }

    /// Scrolling over the pinned columns moves the body with them. Offsets
    /// that already match end the round trip between the two scrollables.
    fn on_pinned_scroll(&mut self, viewport: Viewport) -> Task<Message> {
        let y = viewport.absolute_offset().y;
        self.viewport_height = viewport.bounds().height;
        if self.follow_y(y) {
            scroll_to(body_id(), AbsoluteOffset { x: None, y: Some(y) })
        } else {
            Task::none()
        }
    }

    /// Records a new vertical offset; false if it was already there.
    fn follow_y(&mut self, y: f32) -> bool {
        let moved = (y - self.scroll_y).abs() > f32::EPSILON;
        self.scroll_y = y;
        moved
    }

    /// Selects one cell or row, dropping any Shift/Ctrl selection.
    pub fn select(&mut self, selection: Selection) {
        self.blocks.clear();
        self.anchor = None;
        self.focus(selection);
        self.refresh_single_stats();
    }

    /// Makes `selection` the active one, keeping other selected blocks.
    fn focus(&mut self, selection: Selection) {
        self.selected = Some(selection);
        if let Some(previous) = self.inspector.take() {
            let mut inspector = Inspector::new(self.selected, &self.rows);
            // An open profile follows the selected cell to its column; a row
            // selection goes back to the row details.
            if let Some(profile) = previous.profile {
                inspector.profile = match selection {
                    Selection::Cell { column, .. } if column == profile.column => Some(profile),
                    _ => self.column_profile(),
                };
            }
            self.inspector = Some(inspector);
        }
    }

    /// Opens (or closes) the profile of the selected cell's column in the inspector.
    pub fn profile(&mut self, open: bool) -> Task<Message> {
        let profile = if open { self.column_profile() } else { None };
        if let Some(inspector) = &mut self.inspector {
            inspector.profile = profile;
        }
        Inspector::scroll_top()
    }

    /// Statistics for the selected cell's column over the loaded rows that
    /// pass the local filter. `None` without a cell selection.
    pub fn column_profile(&self) -> Option<Profile> {
        let Selection::Cell { column, .. } = self.selected? else {
            return None;
        };
        let meta = self.columns.get(column)?;
        let filtered = self.local.as_ref().is_some_and(|(view, _)| view.filtered());
        Some(Profile::new(
            column,
            meta,
            self.visible_rows(),
            self.has_more,
            filtered,
        ))
    }

    pub fn inspect(&mut self, open: bool) -> Task<Message> {
        if open {
            self.inspector
                .get_or_insert_with(|| Inspector::new(self.selected, &self.rows));
            Inspector::scroll_top()
        } else {
            self.inspector = None;
            Task::none()
        }
    }

    pub fn inspecting(&self) -> bool {
        self.inspector.is_some()
    }

    pub fn show_raw(&mut self, raw: bool) -> Task<Message> {
        if let Some(inspector) = &mut self.inspector {
            inspector.raw = raw;
        }
        Inspector::scroll_top()
    }

    pub fn resize(&mut self, index: usize, width: f32, extra: f32) {
        if index >= self.widths.len() {
            return;
        }
        // Freeze the displayed widths on the first drag. Re-distributing spare
        // space while dragging would move the handle away from the pointer.
        let (_, widths) = self.manual.get_or_insert_with(|| {
            (
                Arc::clone(&self.columns),
                self.widths.iter().map(|w| w + extra).collect(),
            )
        });
        widths[index] = width.clamp(MIN_COLUMN_WIDTH, 2048.0);
    }

    pub fn auto_fit(&mut self) -> Task<Message> {
        self.manual = None;
        self.scroll_x = 0.0;
        self.restore_scroll()
    }

    fn widths(&self) -> &[f32] {
        self.manual.as_ref().map_or(&self.widths, |(_, widths)| widths)
    }

    fn width(&self, column: usize) -> f32 {
        self.widths().get(column).copied().unwrap_or(MIN_COLUMN_WIDTH)
    }

    /// Grid interactions that need nothing from the rest of the app. The app
    /// handles `Choose`, `Copy`, `HeaderRelease`, `Follow` and `Profile` itself.
    pub fn apply(&mut self, action: GridAction) -> Task<Message> {
        match action {
            GridAction::Pressed(modifiers) => self.modifiers = modifiers,
            GridAction::Click { position, column } => return self.click(position, column),
            GridAction::Step { step, extend } => return self.step(step, extend),
            GridAction::Target(target) => self.target(target),
            GridAction::Menu(point) => self.menu = self.target.take().map(|target| (target, point)),
            GridAction::CloseMenu => self.menu = None,
            GridAction::HeaderPress(column) => self.drag = Some((column, column)),
            GridAction::HeaderHover(column) => {
                if let Some((_, over)) = &mut self.drag {
                    *over = column;
                }
            }
            GridAction::HeaderLeave => self.drag = None,
            GridAction::PinnedScrolled(viewport) => return self.on_pinned_scroll(viewport),
            GridAction::Pin(column, pin) => {
                self.layout.pin(column, pin);
                self.layout_changed();
            }
            GridAction::Hide(column) => {
                self.layout.hide(column);
                self.layout_changed();
            }
            GridAction::Show(column) => {
                self.layout.show(column);
                self.layout_changed();
            }
            GridAction::ShowAll => {
                self.layout.show_all();
                self.layout_changed();
            }
            GridAction::ResetLayout => {
                self.layout = ColumnLayout::new(self.columns.len());
                self.layout_changed();
                return self.auto_fit();
            }
            GridAction::StatsReady
            | GridAction::Choose(_)
            | GridAction::Copy { .. }
            | GridAction::HeaderRelease
            | GridAction::Follow(_)
            | GridAction::Profile => {}
        }
        Task::none()
    }

    /// Display positions of selected blocks change with the layout.
    fn layout_changed(&mut self) {
        self.blocks.clear();
        self.anchor = None;
        self.refresh_single_stats();
        self.menu = None;
    }

    /// Looks up the foreign keys of the cell under the open menu. `source` is the
    /// table whose rows the grid shows, or `None` for the result of a free query.
    pub fn find_references(&mut self, source: Option<(&Schema, &TableRef)>) {
        self.references = match (source, self.menu) {
            (Some((schema, table)), Some((MenuTarget::Cell { position, column }, _)))
                if position < self.visible_count() && column < self.columns.len() =>
            {
                let row = &self.rows[self.source_index(position)];
                schema.references(table, &self.columns[column].name, |name| {
                    let index = self.columns.iter().position(|meta| meta.name == name)?;
                    row.get(index).cloned()
                })
            }
            _ => Vec::new(),
        };
    }

    pub fn references(&self) -> &[Reference] {
        &self.references
    }

    pub fn menu_open(&self) -> bool {
        self.menu.is_some()
    }

    pub fn close_menu(&mut self) {
        self.menu = None;
    }

    /// True if the user moved, pinned or hid columns, or resized them.
    pub fn layout_customized(&self) -> bool {
        !self.layout.is_original() || self.manual.is_some()
    }

    pub fn hidden_columns(&self) -> usize {
        self.layout.hidden().count()
    }

    /// Ends a header press: a drop on another column moves the dragged one
    /// there; a plain click returns the column to sort by.
    pub fn header_release(&mut self) -> Option<usize> {
        let (column, over) = self.drag.take()?;
        if column == over {
            return Some(column);
        }
        if self.layout.move_to(column, over) {
            self.layout_changed();
        }
        None
    }

    /// Plain click selects one cell or row, Ctrl/Cmd adds it to the
    /// selection and Shift extends the newest block from the anchor.
    fn click(&mut self, position: usize, column: Option<usize>) -> Task<Message> {
        if position >= self.visible_count() {
            return Task::none();
        }
        let row = self.source_index(position);
        let last = self.layout.display().len().saturating_sub(1);
        let (display, selection) = match column {
            Some(column) => match self.layout.display_index(column) {
                Some(display) => (display, Selection::Cell { row, column }),
                None => return Task::none(),
            },
            None => (0, Selection::Row(row)),
        };
        let block = |from: (usize, usize)| match column {
            Some(_) => Block::new(from, (position, display)),
            None => Block::new((from.0, 0), (position, last)),
        };
        if let Some(anchor) = self.anchor.filter(|_| self.modifiers.shift()) {
            self.blocks.pop();
            self.blocks.push(block(anchor));
            return self.refresh_range_stats();
        }
        if self.modifiers.command() && self.selected.is_some() {
            if self.blocks.is_empty() {
                self.blocks.extend(self.selected_block());
            }
            self.blocks.push(block((position, display)));
            self.anchor = Some((position, display));
            self.focus(selection);
            return self.refresh_range_stats();
        }
        self.select(selection);
        self.anchor = Some((position, display));
        Task::none()
    }

    /// Moves the selection with a key and scrolls to it. Without a selection,
    /// the first press picks the first cell in view.
    fn step(&mut self, step: Step, extend: bool) -> Task<Message> {
        let display = self.layout.display();
        let (Some(last_row), Some(last_column)) =
            (self.visible_count().checked_sub(1), display.len().checked_sub(1))
        else {
            return Task::none();
        };
        let whole_row = matches!(self.selected, Some(Selection::Row(_)));
        let sideways = matches!(step, Step::Left | Step::Right | Step::Home | Step::End);
        let active = self.selected_block().map(|block| (block.top, block.left));
        let (row, column) = match active {
            None => (((self.scroll_y / ROW_HEIGHT).ceil() as usize).min(last_row), 0),
            // A whole row has no side to grow to.
            Some(_) if whole_row && extend && sideways => return Task::none(),
            Some(active) => {
                let (row, column) = if extend { self.moving_end(active) } else { active };
                let page = ((self.viewport_height / ROW_HEIGHT) as usize)
                    .saturating_sub(1)
                    .max(1);
                match step {
                    Step::Left => (row, column.saturating_sub(1)),
                    // From a whole row, the first step goes into its first cell.
                    Step::Right => (row, (column + usize::from(!whole_row)).min(last_column)),
                    Step::Up => (row.saturating_sub(1), column),
                    Step::Down => ((row + 1).min(last_row), column),
                    Step::PageUp => (row.saturating_sub(page), column),
                    Step::PageDown => ((row + page).min(last_row), column),
                    Step::Home => (row, 0),
                    Step::End => (row, last_column),
                    Step::First => (0, 0),
                    Step::Last => (last_row, last_column),
                }
            }
        };
        let target = (!whole_row || sideways || active.is_none()).then(|| display[column]);
        self.menu = None;
        if self.blocks.is_empty() {
            self.anchor = active;
        }
        self.modifiers = if extend {
            keyboard::Modifiers::SHIFT
        } else {
            keyboard::Modifiers::empty()
        };
        let task = self.click(row, target);
        self.modifiers = keyboard::Modifiers::empty();
        Task::batch([task, self.show_cell(row, target.and(Some(column)))])
    }

    /// Scrolls to the selected cell or row.
    pub fn show_selected(&self) -> Task<Message> {
        let whole_row = matches!(self.selected, Some(Selection::Row(_)));
        match self.selected_block() {
            Some(block) => self.show_cell(block.top, (!whole_row).then_some(block.left)),
            None => Task::none(),
        }
    }

    fn show_cell(&self, row: usize, column: Option<usize>) -> Task<Message> {
        let (down, across) = self.cell_area(row, column.unwrap_or(0));
        crate::focus::show(body_id(), down, column.and(across))
    }

    /// Where a displayed cell is in the scrolling part of the grid, down and
    /// across. A pinned column is not in it.
    pub fn cell_area(&self, row: usize, column: usize) -> ((f32, f32), Option<(f32, f32)>) {
        let display = self.layout.display();
        let across = display
            .get(self.layout.pinned_count()..=column)
            .and_then(<[usize]>::split_last)
            .map(|(&last, before)| (before.iter().map(|&c| self.width(c)).sum(), self.width(last)));
        ((row as f32 * ROW_HEIGHT, ROW_HEIGHT), across)
    }

    /// The corner of the newest block that Shift moves: the one opposite the anchor.
    fn moving_end(&self, active: (usize, usize)) -> (usize, usize) {
        let (Some(block), Some((row, column))) = (self.blocks.last(), self.anchor) else {
            return active;
        };
        (
            if block.top == row { block.bottom } else { block.top },
            if block.left == column {
                block.right
            } else {
                block.left
            },
        )
    }

    /// Right-click: remembers the target and selects it unless it is already
    /// part of the selection, as spreadsheets do.
    fn target(&mut self, target: MenuTarget) {
        self.target = Some(target);
        self.modifiers = keyboard::Modifiers::default();
        match target {
            MenuTarget::Cell { position, column } if !self.is_cell_selected(position, column) => {
                let _ = self.click(position, Some(column));
            }
            MenuTarget::Row(position) if !self.is_row_selected(position) => {
                let _ = self.click(position, None);
            }
            _ => {}
        }
    }

    /// The single selection as a block, when its display position is known.
    fn selected_block(&self) -> Option<Block> {
        let last = self.layout.display().len().checked_sub(1)?;
        match self.selected? {
            Selection::Cell { row, column } => {
                let position = self.position_of(row)?;
                let display = self.layout.display_index(column)?;
                Some(Block::new((position, display), (position, display)))
            }
            Selection::Row(row) => {
                let position = self.position_of(row)?;
                Some(Block::new((position, 0), (position, last)))
            }
        }
    }

    /// Display position of a source row: the anchor's when it matches, else a search.
    fn position_of(&self, row: usize) -> Option<usize> {
        if let Some((position, _)) = self.anchor {
            if position < self.visible_count() && self.source_index(position) == row {
                return Some(position);
            }
        }
        match &self.local {
            Some((_, indices)) => indices.iter().position(|&index| index == row),
            None => (row < self.rows.len()).then_some(row),
        }
    }

    fn is_row_selected(&self, position: usize) -> bool {
        let last = self.layout.display().len().saturating_sub(1);
        position < self.visible_count()
            && (self.selected == Some(Selection::Row(self.source_index(position)))
                || self
                    .blocks
                    .iter()
                    .any(|block| block.left == 0 && block.right >= last && block.contains(position, 0)))
    }

    fn is_cell_selected(&self, position: usize, column: usize) -> bool {
        if position >= self.visible_count() {
            return false;
        }
        let row = self.source_index(position);
        self.selected == Some(Selection::Cell { row, column })
            || self.selected == Some(Selection::Row(row))
            || (!self.blocks.is_empty()
                && self
                    .layout
                    .display_index(column)
                    .is_some_and(|display| self.blocks.iter().any(|block| block.contains(position, display))))
    }

    /// The Shift/Ctrl blocks, or the single selection as one block.
    fn current_blocks(&self) -> Vec<Block> {
        if self.blocks.is_empty() {
            self.selected_block().into_iter().collect()
        } else {
            self.blocks.clone()
        }
    }

    /// Selected cells as tab-separated rows in display order, the format
    /// Excel and other spreadsheets paste into separate cells. Cells between
    /// separate blocks stay empty so every value keeps its relative place.
    /// Also returns how many cells were copied.
    pub fn copy_text(&self, headers: bool) -> Option<(String, usize)> {
        let blocks = self.current_blocks();
        let display = self.layout.display();
        let (last_row, last_column) = (
            self.visible_count().checked_sub(1)?,
            display.len().checked_sub(1)?,
        );
        let rows = cells::span(blocks.iter().map(|b| (b.top, b.bottom.min(last_row))));
        let columns = cells::span(blocks.iter().map(|b| (b.left, b.right.min(last_column))));
        if rows.is_empty() || columns.is_empty() {
            return None;
        }
        let mut lines = Vec::with_capacity(rows.len() + 1);
        if headers {
            let names: Vec<_> = columns
                .iter()
                .map(|&at| tsv_field(&self.columns[display[at]].name))
                .collect();
            lines.push(names.join("\t"));
        }
        let mut copied = 0;
        for &position in &rows {
            let row = &self.rows[self.source_index(position)];
            let fields: Vec<_> = columns
                .iter()
                .map(|&at| {
                    if !blocks.iter().any(|block| block.contains(position, at)) {
                        return String::new();
                    }
                    copied += 1;
                    row.get(display[at])
                        .map_or_else(String::new, |value| tsv_field(&value.to_text()))
                })
                .collect();
            lines.push(fields.join("\t"));
        }
        Some((lines.join("\r\n"), copied))
    }

    /// How many cells Ctrl/Cmd+C would copy.
    pub fn selected_cell_count(&self) -> usize {
        self.stats.as_ref().map_or_else(
            || usize::from(self.selected_block().is_some()),
            |stats| stats.cells,
        )
    }

    /// Text for the clipboard, plus what was copied: a single cell's full
    /// value, otherwise the selected cells as spreadsheet rows.
    pub fn selected_text(&self) -> Option<(String, String)> {
        match (self.blocks.is_empty(), self.selected?) {
            (true, Selection::Cell { row, column }) => {
                let value = self.rows.get(row)?.get(column)?;
                Some((value.to_text().into_owned(), "Cell".into()))
            }
            (true, Selection::Row(_)) => self.copy_text(false).map(|(text, _)| (text, "Row".into())),
            (false, _) => self
                .copy_text(false)
                .map(|(text, cells)| (text, format!("{cells} cells"))),
        }
    }

    /// The selected block in `format`; see [`Self::selection_rows`].
    pub fn selection_as(&self, format: CopyFormat) -> Result<String, &'static str> {
        let (columns, rows) = self.selection_rows()?;
        format_rows(format, &columns, &rows).ok_or("The selection could not be copied")
    }

    /// The selected block in display order, with its columns.
    /// Only one rectangle can be copied this way, so no unselected cell ever
    /// fills a gap between separate ranges.
    pub fn selection_rows(&self) -> Result<(Vec<ColumnMeta>, Vec<DataRow>), &'static str> {
        const PICK: &str = "Click a cell or drag over cells, then copy the selection";
        if self.selected.is_none() {
            return Err(PICK);
        }
        let blocks = self.current_blocks();
        let display = self.layout.display();
        let (Some(last_row), Some(last_column)) =
            (self.visible_count().checked_sub(1), display.len().checked_sub(1))
        else {
            return Err(PICK);
        };
        let rows = cells::span(blocks.iter().map(|b| (b.top, b.bottom.min(last_row))));
        let columns = cells::span(blocks.iter().map(|b| (b.left, b.right.min(last_column))));
        let contiguous = |span: &[usize]| {
            span.first()
                .zip(span.last())
                .is_some_and(|(first, last)| last - first + 1 == span.len())
        };
        if !contiguous(&rows)
            || !contiguous(&columns)
            || self.selected_cell_count() != rows.len() * columns.len()
        {
            return Err("Copy selection as needs one rectangular range. Select a single range, or use Copy for separate ranges");
        }
        let names = columns
            .iter()
            .map(|&at| self.columns[display[at]].clone())
            .collect();
        let values = rows
            .iter()
            .map(|&position| {
                let row = &self.rows[self.source_index(position)];
                columns
                    .iter()
                    .map(|&at| {
                        row.get(display[at])
                            .cloned()
                            .unwrap_or(castordb_core::Value::Null)
                    })
                    .collect()
            })
            .collect();
        Ok((names, values))
    }

    /// The row of the selected cell or row.
    pub fn selected_row(&self) -> Option<&DataRow> {
        let (Selection::Cell { row, .. } | Selection::Row(row)) = self.selected?;
        self.rows.get(row)
    }

    /// The selected row with its column names, in `format`.
    pub fn selected_row_as(&self, format: CopyFormat) -> Option<String> {
        format_row(format, &self.columns, self.selected_row()?)
    }

    pub fn columns(&self) -> &Arc<[ColumnMeta]> {
        &self.columns
    }

    pub fn rows(&self) -> &Arc<Vec<DataRow>> {
        &self.rows
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn has_more(&self) -> bool {
        self.has_more
    }

    pub fn is_complete(&self) -> bool {
        self.complete
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    fn visible_range(&self) -> (usize, usize) {
        let first = (self.scroll_y / ROW_HEIGHT).floor().max(0.0) as usize;
        let count = (self.viewport_height / ROW_HEIGHT).ceil().max(0.0) as usize;
        let start = first.saturating_sub(OVERSCAN_ROWS).min(self.visible_count());
        let end = (first + count + OVERSCAN_ROWS).min(self.visible_count());
        (start, end)
    }

    pub fn view(&self, sort: Option<Sort>) -> Element<'_, Message> {
        let body = iced::widget::responsive(move |size| {
            // Keep the grid at the same widget-tree position when toggling
            // the inspector, preserving the virtual viewport and sticky header.
            let detail = if self.inspecting() {
                (size.width * 0.36).clamp(246.0, 480.0)
            } else {
                0.0
            };
            let width = (size.width - detail).max(0.0);
            let grid = self.view_at_width(width, sort, None);
            let mut layers = stack![pointer::pointer(
                container(grid).width(Fill).height(Fill).clip(true)
            )];
            if let Some((target, at)) = self.menu {
                layers = layers.push(menu::view(self, target, at, Size::new(width, size.height)));
            }
            let mut layout = iced::widget::row![container(layers).width(Fill).height(Fill)];
            if let Some(inspector) = &self.inspector {
                layout = layout
                    .push(
                        container(space())
                            .width(1)
                            .height(Fill)
                            .style(ui::surface(ui::LINE)),
                    )
                    .push(
                        container(inspector.view(self.selected, &self.columns, &self.rows))
                            .width(detail - 1.0)
                            .height(Fill),
                    );
            }
            layout.into()
        });
        // Keep the viewport mounted when the selection bar appears or disappears.
        let mut grid = column![container(body).width(Fill).height(Fill)];
        if let Some(stats) = &self.stats {
            grid = grid.push(ui::divider()).push(stats.view());
        }
        grid.into()
    }

    /// The grid in table-edit mode: no inspector, double-click edits.
    pub fn edit_view<'a>(&'a self, editing: &'a Editing) -> Element<'a, Message> {
        iced::widget::responsive(move |size| self.view_at_width(size.width, None, Some(editing))).into()
    }

    /// Row numbers and pinned columns stay on the left while the other
    /// columns scroll horizontally. Both sides scroll vertically together.
    fn view_at_width<'a>(
        &'a self,
        available: f32,
        sort: Option<Sort>,
        editing: Option<&'a Editing>,
    ) -> Element<'a, Message> {
        // Table editing shows every column in its original place.
        let original: Vec<usize>;
        let (display, pinned_count) = if editing.is_some() {
            original = (0..self.columns.len()).collect();
            (&original[..], 0)
        } else {
            (self.layout.display(), self.layout.pinned_count())
        };
        let (pinned, scrolling) = display.split_at(pinned_count);
        let natural = ROW_NUMBER_WIDTH + display.iter().map(|&column| self.width(column)).sum::<f32>();
        let extra = if self.manual.is_some() {
            0.0
        } else {
            (available - natural).max(0.0) / display.len().max(1) as f32
        };
        let edge = if pinned.is_empty() { 0.0 } else { PIN_EDGE };
        let left_width = ROW_NUMBER_WIDTH + pinned.iter().map(|&c| self.width(c) + extra).sum::<f32>();
        let right_width = scrolling
            .iter()
            .map(|&c| self.width(c) + extra)
            .sum::<f32>()
            .max(available - left_width - edge);

        let left_header = self
            .header_row(
                Row::new().push(Self::header_number()),
                pinned,
                sort,
                editing,
                extra,
            )
            .width(left_width)
            .height(HEADER_HEIGHT);
        let right_header = self
            .header_row(Row::new(), scrolling, sort, editing, extra)
            .width(right_width)
            .height(HEADER_HEIGHT);
        // The scrolling header lives in its own (scrollbar-less) horizontal
        // scrollable, kept in sync with the body, so it stays visible while
        // scrolling down.
        let right_header = Scrollable::new(right_header)
            .id(header_id())
            .direction(Direction::Horizontal(Scrollbar::new().width(0).scroller_width(0)));
        let header = iced::widget::row![left_header, pin_edge(edge, HEADER_HEIGHT), right_header];
        let header: Element<'a, Message> = if editing.is_some() {
            header.into()
        } else {
            let area = mouse_area(header).on_release(GridAction::HeaderRelease.into());
            if self.drag.is_some() {
                area.on_exit(GridAction::HeaderLeave.into()).into()
            } else {
                area.into()
            }
        };

        if self.visible_count() == 0 {
            let empty = container(text("No rows to display").size(14).color(ui::MUTED)).center(Fill);
            return column![header, empty].into();
        }
        let (start, end) = self.visible_range();
        let before = start as f32 * ROW_HEIGHT;
        let after = (self.visible_count() - end) as f32 * ROW_HEIGHT;
        let mut left = Column::new().width(left_width).push(space().height(before));
        let mut right = Column::new().width(right_width).push(space().height(before));
        for position in start..end {
            let (pinned_cells, scrolling_cells) =
                self.row_view(position, (pinned, scrolling), extra, editing);
            left = left.push(pinned_cells);
            right = right.push(scrolling_cells);
        }
        left = left.push(space().height(after));
        right = right.push(space().height(after));

        let left = Scrollable::new(left)
            .id(pinned_id())
            .direction(Direction::Vertical(Scrollbar::new().width(0).scroller_width(0)))
            .on_scroll(|viewport| GridAction::PinnedScrolled(viewport).into())
            .width(left_width)
            .height(Fill);
        let right = Scrollable::new(right)
            .id(body_id())
            .direction(Direction::Both {
                vertical: Scrollbar::default(),
                horizontal: Scrollbar::default(),
            })
            .on_scroll(Message::GridScrolled)
            .width(Fill)
            .height(Fill);

        column![header, iced::widget::row![left, pin_edge(edge, Fill), right]].into()
    }

    fn header_number() -> Element<'static, Message> {
        header_cell("#", "", ROW_NUMBER_WIDTH, HeaderLook::Normal)
    }

    fn header_row<'a>(
        &'a self,
        mut row: Row<'a, Message>,
        columns: &[usize],
        sort: Option<Sort>,
        editing: Option<&'a Editing>,
        extra: f32,
    ) -> Row<'a, Message> {
        for &index in columns {
            let Some(column) = self.columns.get(index) else {
                continue;
            };
            let width = self.width(index) + extra;
            let arrow = match sort.filter(|sort| sort.column == index) {
                Some(sort) if sort.descending => "↓ ",
                Some(_) => "↑ ",
                None => "",
            };
            let label = format!("{arrow}{}", column.name);
            let kind = if column.type_name.eq_ignore_ascii_case("null") {
                "dynamic"
            } else {
                &column.type_name
            };
            if editing.is_some() {
                row = row.push(header_cell(label, kind, width, HeaderLook::Normal));
                continue;
            }
            let look = match self.drag {
                Some((dragged, _)) if dragged == index => HeaderLook::Dragged,
                Some((dragged, over))
                    if over == index && self.layout.is_pinned(dragged) == self.layout.is_pinned(index) =>
                {
                    HeaderLook::Target
                }
                _ => HeaderLook::Normal,
            };
            let mut area = mouse_area(header_cell(label, kind, width - grip::WIDTH, look))
                .interaction(if self.drag.is_some() {
                    iced::mouse::Interaction::Grabbing
                } else {
                    iced::mouse::Interaction::Pointer
                })
                .on_press(GridAction::HeaderPress(index).into())
                .on_right_press(GridAction::Target(MenuTarget::Header(index)).into());
            if self.drag.is_some() {
                area = area.on_enter(GridAction::HeaderHover(index).into());
            }
            row = row.push(area).push(grip::grip(index, width, extra));
        }
        row
    }

    /// One row split into its pinned part (with the row number) and the rest.
    fn row_view<'a>(
        &'a self,
        position: usize,
        (pinned, scrolling): (&[usize], &[usize]),
        extra: f32,
        editing: Option<&'a Editing>,
    ) -> (Element<'a, Message>, Element<'a, Message>) {
        let index = self.source_index(position);
        let Some(values) = self.rows.get(index) else {
            return (
                space().height(ROW_HEIGHT).into(),
                space().height(ROW_HEIGHT).into(),
            );
        };
        let striped = position % 2 == 1;
        let row_selected = self.is_row_selected(position);
        let number = mouse_area(cell(
            text((position + 1).to_string()).size(12),
            ROW_NUMBER_WIDTH,
            if row_selected {
                CellStyle::Selected
            } else {
                CellStyle::RowNumber
            },
        ));
        // In table-edit mode a double-click edits; the inspector is for browsing.
        let number = match editing {
            Some(_) => number.on_press(Message::GridSelect(Selection::Row(index))),
            None => number
                .on_press(
                    GridAction::Click {
                        position,
                        column: None,
                    }
                    .into(),
                )
                .on_right_press(GridAction::Target(MenuTarget::Row(position)).into())
                .on_double_click(Message::OpenInspector),
        };
        let data = |row: Row<'a, Message>, columns: &[usize]| {
            columns
                .iter()
                .fold(row, |row, &column| {
                    row.push(self.data_cell(
                        position,
                        index,
                        column,
                        values,
                        extra,
                        editing,
                        striped,
                        row_selected,
                    ))
                })
                .height(ROW_HEIGHT)
        };
        (
            data(Row::new().push(number), pinned).into(),
            data(Row::new(), scrolling).into(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn data_cell<'a>(
        &'a self,
        position: usize,
        index: usize,
        column: usize,
        values: &'a DataRow,
        extra: f32,
        editing: Option<&'a Editing>,
        striped: bool,
        row_selected: bool,
    ) -> Element<'a, Message> {
        let width = self.width(column) + extra;
        let Some(value) = values.get(column) else {
            return space().width(width).height(ROW_HEIGHT).into();
        };
        let change = editing.and_then(|e| e.changed(index, column));
        let value = change.unwrap_or(value);
        let style = if editing.is_some_and(|e| e.deleted(index)) {
            CellStyle::Deleted
        } else if change.is_some() {
            CellStyle::Pending
        } else if row_selected || self.is_cell_selected(position, column) {
            CellStyle::Selected
        } else if value.is_null() {
            CellStyle::Null
        } else {
            CellStyle::Normal { striped }
        };
        let mut content = text(value.preview(PREVIEW_CHARS))
            .size(13)
            .wrapping(Wrapping::None);
        if value.is_null() {
            content = content.font(ITALIC);
        }
        let area = mouse_area(cell(content, width, style));
        match editing {
            Some(_) => area
                .on_press(Message::GridSelect(Selection::Cell { row: index, column }))
                .on_double_click(Message::Edit(editing::Action::Select(
                    Target::Existing(index),
                    column,
                )))
                .into(),
            None => area
                .on_press(
                    GridAction::Click {
                        position,
                        column: Some(column),
                    }
                    .into(),
                )
                .on_right_press(GridAction::Target(MenuTarget::Cell { position, column }).into())
                .on_double_click(Message::OpenInspector)
                .into(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum CellStyle {
    Pending,
    Deleted,
    Normal { striped: bool },
    Null,
    Selected,
    RowNumber,
}

fn cell<'a>(content: impl Into<Element<'a, Message>>, width: f32, style: CellStyle) -> Element<'a, Message> {
    container(content)
        .width(width)
        .height(ROW_HEIGHT)
        .padding([0, 12])
        .align_y(Vertical::Center)
        .clip(true)
        .style(move |_| {
            let (background, text_color) = match style {
                CellStyle::Normal { striped } => (if striped { ui::PANEL } else { ui::BASE }, ui::TEXT),
                CellStyle::Null => (
                    ui::tone(iced::color!(0x242332), iced::color!(0xf3ecf8)),
                    ui::PURPLE,
                ),
                CellStyle::Selected => (ui::TINT, ui::ACCENT),
                CellStyle::Pending => (
                    ui::tone(iced::color!(0x3e3027), iced::color!(0xfdeedd)),
                    ui::ORANGE,
                ),
                CellStyle::Deleted => (ui::tone(iced::color!(0x41232f), iced::color!(0xfce3e6)), ui::RED),
                CellStyle::RowNumber => (ui::PANEL, ui::MUTED),
            };
            container::Style {
                background: Some(background.into()),
                text_color: Some(text_color.get()),
                border: Border {
                    color: if matches!(style, CellStyle::Selected) {
                        ui::ACCENT.get()
                    } else {
                        ui::LINE.get()
                    },
                    width: 0.5,
                    radius: 0.0.into(),
                },
                ..container::Style::default()
            }
        })
        .into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeaderLook {
    Normal,
    /// The header being dragged.
    Dragged,
    /// Where the dragged column would land.
    Target,
}

/// The line between pinned and scrolling columns.
fn pin_edge(width: f32, height: impl Into<iced::Length>) -> Element<'static, Message> {
    container(space())
        .width(width)
        .height(height)
        .style(ui::surface(ui::ACCENT.scale_alpha(0.45)))
        .into()
}

fn header_cell(
    name: impl Into<String>,
    type_name: &str,
    width: f32,
    look: HeaderLook,
) -> Element<'static, Message> {
    container(
        column![
            text(name.into()).size(13).font(BOLD).wrapping(Wrapping::None),
            text(type_name.to_lowercase())
                .size(11)
                .color(ui::MUTED)
                .wrapping(Wrapping::None),
        ]
        .spacing(1),
    )
    .width(width)
    .height(HEADER_HEIGHT)
    .padding([2, 12])
    .align_y(Vertical::Center)
    .clip(true)
    .style(move |_| container::Style {
        background: Some(
            match look {
                HeaderLook::Normal => ui::RAISED,
                HeaderLook::Dragged => ui::TINT,
                HeaderLook::Target => ui::tone(iced::color!(0x24403c), iced::color!(0xbfe7dc)),
            }
            .into(),
        ),
        border: Border {
            color: if look == HeaderLook::Normal {
                ui::LINE.get()
            } else {
                ui::ACCENT.get()
            },
            width: if look == HeaderLook::Target { 1.5 } else { 0.5 },
            radius: 0.0.into(),
        },
        ..container::Style::default()
    })
    .into()
}

/// Estimates a width per column from its header and a sample of rows.
fn column_widths(columns: &[ColumnMeta], rows: &[DataRow]) -> Vec<f32> {
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let header_chars = (column.name.chars().count() + 2).max(column.type_name.chars().count());
            let widest = rows
                .iter()
                .take(WIDTH_SAMPLE_ROWS)
                .filter_map(|row| row.get(index))
                .map(|value| value.preview(PREVIEW_CHARS).chars().count())
                .fold(header_chars, usize::max);
            (widest as f32 * CHAR_WIDTH + 32.0).clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use castordb_core::Value;

    #[test]
    fn inspector_follows_the_source_selection_and_never_changes_copy_text() {
        let json = format!(r#"{{ "title":"{}","id":9 }}"#, "x".repeat(200));
        let mut grid = grid_with(vec![
            vec![Value::Int(12), Value::Null],
            vec![Value::Int(9), Value::Text(json.clone())],
        ]);
        let mut view = Browse::default();
        view.cycle_sort(0);
        let _ = grid.apply_local(&view);
        let first = grid.local.as_ref().unwrap().1[0];
        grid.select(Selection::Cell {
            row: first,
            column: 1,
        });
        let _ = grid.inspect(true);
        assert_eq!(grid.selected_text().unwrap().0, json);
        let _ = grid.show_raw(true);
        assert_eq!(grid.selected_text().unwrap().0, json);
        grid.select(Selection::Row(first));
        assert!(grid.inspecting());
        assert!(grid.selected_text().unwrap().0.starts_with("9\t"));
        let _ = grid.apply_local(&Browse::default());
        assert!(!grid.inspecting());
        assert!(grid.selected_text().is_none());
    }

    #[test]
    fn profile_follows_the_selected_column_filters_and_new_rows() {
        let mut grid = ResultGrid::default();
        grid.append(Page {
            columns: Arc::from(vec![
                ColumnMeta {
                    name: "id".into(),
                    type_name: "INTEGER".into(),
                },
                ColumnMeta {
                    name: "note".into(),
                    type_name: "TEXT".into(),
                },
            ]),
            rows: vec![
                vec![Value::Int(1), Value::Text("a".into())],
                vec![Value::Int(2), Value::Null],
                vec![Value::Int(3), Value::Text("a".into())],
            ],
            done: false,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        // Needs an open inspector and a cell, not a row.
        let _ = grid.profile(true);
        assert!(!grid.inspecting());
        grid.select(Selection::Row(0));
        let _ = grid.inspect(true);
        let _ = grid.profile(true);
        assert!(grid.inspector.as_ref().unwrap().profile.is_none());

        grid.select(Selection::Cell { row: 0, column: 1 });
        let _ = grid.profile(true);
        let profile = |grid: &ResultGrid| grid.inspector.as_ref().unwrap().profile.clone().unwrap();
        let note = profile(&grid);
        assert_eq!(
            (note.name.as_str(), note.rows, note.nulls, note.distinct),
            ("note", 3, 1, 1)
        );
        assert!(note.partial && !note.filtered);

        // Another cell in the column keeps the profile; another column re-profiles.
        grid.select(Selection::Cell { row: 2, column: 1 });
        assert_eq!(profile(&grid), note);
        grid.select(Selection::Cell { row: 1, column: 0 });
        let id = profile(&grid);
        assert_eq!((id.name.as_str(), id.distinct), ("id", 3));
        assert!(matches!(id.summary, crate::profiling::Summary::Numeric { .. }));

        // Loaded pages are included; the last one clears the partial flag.
        grid.append(Page {
            columns: grid.columns.clone(),
            rows: vec![vec![Value::Int(4), Value::Null]],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        let id = profile(&grid);
        assert_eq!(id.rows, 4);
        assert!(!id.partial);

        // A local filter limits the rows analyzed and says so.
        let view = Browse {
            search: "a".into(),
            ..Browse::default()
        };
        let _ = grid.apply_local(&view);
        assert_eq!(grid.visible_count(), 2);
        let _ = grid.inspect(true);
        grid.select(Selection::Cell { row: 0, column: 1 });
        let _ = grid.profile(true);
        let note = profile(&grid);
        assert_eq!((note.rows, note.nulls, note.filtered), (2, 0, true));

        // A row selection or "Value" goes back to the selection details.
        grid.select(Selection::Row(0));
        assert!(grid.inspector.as_ref().unwrap().profile.is_none());
        grid.select(Selection::Cell { row: 0, column: 1 });
        let _ = grid.profile(true);
        let _ = grid.profile(false);
        assert!(grid.inspector.as_ref().unwrap().profile.is_none());
    }

    #[test]
    fn manual_widths_freeze_neighbours_and_follow_only_matching_columns() {
        let mut grid = grid_with(vec![vec![Value::Int(2), Value::Null]]);
        let columns = grid.columns.clone();
        let auto = grid.widths().to_owned();
        grid.resize(1, 520.0, 60.0);
        assert_eq!(grid.widths(), [auto[0] + 60.0, 520.0]);
        grid.resize(0, -50.0, 0.0);
        assert_eq!(grid.widths(), [MIN_COLUMN_WIDTH, 520.0]);
        let _ = grid.reset();
        grid.append(Page {
            columns,
            rows: vec![],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        assert_eq!(grid.widths()[1], 520.0);
        let _ = grid.auto_fit();
        assert_eq!(grid.widths(), auto);
        grid.resize(0, 600.0, 0.0);
        let _ = grid.reset();
        grid.append(Page {
            columns: Arc::from([ColumnMeta {
                name: "another".into(),
                type_name: "TEXT".into(),
            }]),
            rows: vec![],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        assert_eq!(grid.widths().len(), 1);
        assert!(grid.manual.is_none());
    }

    #[test]
    fn filtering_then_loading_more_keeps_selection_and_original_rows() {
        use castordb_core::browse::Operator;
        let mut grid = grid_with(vec![
            vec![Value::Int(10), Value::Text("Blue".into())],
            vec![Value::Int(2), Value::Text("blue".into())],
            vec![Value::Int(20), Value::Null],
        ]);
        let mut view = Browse {
            search: "BLUE".into(),
            column: Some(0),
            operator: Operator::Less,
            value: "11".into(),
            ..Browse::default()
        };
        view.cycle_sort(0);
        let _ = grid.apply_local(&view);
        assert_eq!(grid.local.as_ref().unwrap().1.as_slice(), [1, 0]);
        grid.select(Selection::Cell { row: 1, column: 0 });
        grid.append(Page {
            columns: grid.columns.clone(),
            rows: vec![vec![Value::Int(1), Value::Text("blue".into())]],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        assert_eq!(grid.local.as_ref().unwrap().1.as_slice(), [3, 1, 0]);
        assert_eq!(grid.selected_text().unwrap().0, "2");
        assert_eq!(grid.rows()[0][0], Value::Int(10));
        let _ = grid.apply_local(&Browse::default());
        assert_eq!(grid.visible_count(), 4);
        assert!(grid.selected_text().is_none());
    }

    fn grid_with(rows: Vec<DataRow>) -> ResultGrid {
        let mut grid = ResultGrid::default();
        grid.append(Page {
            columns: Arc::from(vec![
                ColumnMeta {
                    name: "id".into(),
                    type_name: "INTEGER".into(),
                },
                ColumnMeta {
                    name: "note".into(),
                    type_name: "TEXT".into(),
                },
            ]),
            rows,
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        grid
    }

    #[test]
    fn copies_a_cell_or_a_whole_row() {
        let mut grid = grid_with(vec![
            vec![Value::Int(1), Value::Text("plain".into())],
            vec![Value::Int(2), Value::Null],
            vec![
                Value::Int(3),
                Value::Text("tab\there, \"quoted\"\nnext line".into()),
            ],
        ]);
        assert_eq!(grid.selected_text(), None);

        grid.select(Selection::Cell { row: 0, column: 1 });
        assert_eq!(grid.selected_text(), Some(("plain".into(), "Cell".into())));

        grid.select(Selection::Row(1));
        // NULL copies as an empty field.
        assert_eq!(grid.selected_text(), Some(("2\t".into(), "Row".into())));

        grid.select(Selection::Row(2));
        assert_eq!(
            grid.selected_text(),
            Some(("3\t\"tab\there, \"\"quoted\"\"\nnext line\"".into(), "Row".into()))
        );

        grid.select(Selection::Row(9));
        assert_eq!(grid.selected_text(), None);
    }

    fn tricky_row() -> (Vec<ColumnMeta>, DataRow) {
        let column = |name: &str| ColumnMeta {
            name: name.into(),
            type_name: String::new(),
        };
        let columns = ["id", "null", "word", "empty", "messy", "id"]
            .map(column)
            .to_vec();
        let row = vec![
            Value::Int(7),
            Value::Null,
            Value::Text("NULL".into()),
            Value::Text(String::new()),
            Value::Text("a,\"b\" | *c*\r\nd\te".into()),
            Value::Float(0.5),
        ];
        (columns, row)
    }

    #[test]
    fn json_copy_keeps_types_null_and_escapes() {
        let (columns, row) = tricky_row();
        let json = format_row(CopyFormat::Json, &columns, &row).unwrap();
        assert_eq!(
            json,
            r#"{"id":7,"null":null,"word":"NULL","empty":"","messy":"a,\"b\" | *c*\r\nd\te","id_2":0.5}"#
        );
    }

    #[test]
    fn csv_copy_quotes_per_rfc_4180_and_tells_null_from_empty() {
        let (columns, row) = tricky_row();
        assert_eq!(
            format_row(CopyFormat::Csv, &columns, &row).unwrap(),
            "id,null,word,empty,messy,id\r\n7,,NULL,\"\",\"a,\"\"b\"\" | *c*\r\nd\te\",0.5"
        );
    }

    #[test]
    fn markdown_copy_escapes_pipes_markup_and_line_breaks() {
        let (columns, row) = tricky_row();
        assert_eq!(
            format_row(CopyFormat::Markdown, &columns, &row).unwrap(),
            "| id | null | word | empty | messy | id |\n\
             | --- | --- | --- | --- | --- | --- |\n\
             | 7 | *NULL* | NULL |  | a,\"b\" \\| \\*c\\*<br>d\te | 0.5 |"
        );
        assert_eq!(markdown_text("*NULL*"), "\\*NULL\\*");
        assert_eq!(
            markdown_text("snake_case \\ `x` <br>"),
            "snake\\_case \\\\ \\`x\\` \\<br>"
        );
    }

    #[test]
    fn copy_as_uses_the_row_of_the_selected_cell() {
        let mut grid = grid_with(vec![
            vec![Value::Int(1), Value::Text("one".into())],
            vec![Value::Int(2), Value::Null],
        ]);
        assert_eq!(grid.selected_row_as(CopyFormat::Json), None);
        grid.select(Selection::Cell { row: 1, column: 0 });
        assert_eq!(
            grid.selected_row_as(CopyFormat::Json).as_deref(),
            Some(r#"{"id":2,"note":null}"#)
        );
        // Ctrl/Cmd+C is unchanged: still just the cell.
        assert_eq!(grid.selected_text(), Some(("2".into(), "Cell".into())));
        grid.select(Selection::Row(0));
        assert_eq!(
            grid.selected_row_as(CopyFormat::Csv).as_deref(),
            Some("id,note\r\n1,one")
        );
    }

    /// A 4×3 grid: columns a, b, c, d; row r holds "r0".."r3" with one NULL.
    fn wide_grid() -> ResultGrid {
        let mut grid = ResultGrid::default();
        let columns: Vec<_> = ["a", "b", "c", "d"]
            .iter()
            .map(|name| ColumnMeta {
                name: (*name).into(),
                type_name: "TEXT".into(),
            })
            .collect();
        let rows = (0..3)
            .map(|r| {
                (0..4)
                    .map(|c| {
                        if (r, c) == (1, 2) {
                            Value::Null
                        } else {
                            Value::Text(format!("{r}{c}"))
                        }
                    })
                    .collect()
            })
            .collect();
        grid.append(Page {
            columns: Arc::from(columns),
            rows,
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        grid
    }

    fn click(grid: &mut ResultGrid, modifiers: keyboard::Modifiers, position: usize, column: Option<usize>) {
        let _ = grid.apply(GridAction::Pressed(modifiers));
        let _ = grid.apply(GridAction::Click { position, column });
    }

    #[test]
    fn shift_and_ctrl_build_rectangles_that_copy_like_a_spreadsheet() {
        use keyboard::Modifiers;
        let mut grid = wide_grid();
        click(&mut grid, Modifiers::empty(), 0, Some(1));
        assert_eq!(grid.selected_text(), Some(("01".into(), "Cell".into())));
        // Shift extends a rectangle from the anchor; NULL copies as empty.
        click(&mut grid, Modifiers::SHIFT, 1, Some(2));
        assert_eq!(
            grid.selected_text(),
            Some(("01\t02\r\n11\t".into(), "4 cells".into()))
        );
        assert_eq!(grid.selected, Some(Selection::Cell { row: 0, column: 1 }));
        assert_eq!(grid.copy_text(true), Some(("b\tc\r\n01\t02\r\n11\t".into(), 4)));
        // Ctrl adds a separate cell; the gap between blocks stays empty.
        click(&mut grid, Modifiers::COMMAND, 2, Some(0));
        assert_eq!(grid.selected, Some(Selection::Cell { row: 2, column: 0 }));
        assert_eq!(grid.selected_cell_count(), 5);
        assert_eq!(grid.selected_text().unwrap().0, "\t01\t02\r\n\t11\t\r\n20\t\t");
        // Shift then reshapes only the newest block.
        click(&mut grid, Modifiers::SHIFT, 2, Some(3));
        assert_eq!(grid.selected_cell_count(), 8);
        // A plain click starts over.
        click(&mut grid, Modifiers::empty(), 2, Some(3));
        assert!(grid.blocks.is_empty());
        assert_eq!(grid.selected_text().unwrap().0, "23");
    }

    #[test]
    fn keys_move_and_extend_the_selection() {
        let mut grid = wide_grid();
        let press = |grid: &mut ResultGrid, step, extend| {
            let _ = grid.apply(GridAction::Step { step, extend });
            grid.selected_text().map(|(text, _)| text).unwrap_or_default()
        };
        // Nothing selected: the first key picks the first cell.
        assert_eq!(press(&mut grid, Step::Down, false), "00");
        assert_eq!(press(&mut grid, Step::Left, false), "00");
        assert_eq!(press(&mut grid, Step::Right, false), "01");
        assert_eq!(press(&mut grid, Step::Down, false), "11");
        assert_eq!(press(&mut grid, Step::End, false), "13");
        assert_eq!(press(&mut grid, Step::PageDown, false), "23");
        assert_eq!(press(&mut grid, Step::Down, false), "23");
        assert_eq!(press(&mut grid, Step::First, false), "00");
        assert_eq!(press(&mut grid, Step::Last, false), "23");

        // Shift grows the range, then shrinks it past the cell it started from.
        assert_eq!(press(&mut grid, Step::Left, true), "22\t23");
        assert_eq!(press(&mut grid, Step::Up, true), "\t13\r\n22\t23");
        assert_eq!(press(&mut grid, Step::Right, true), "13\r\n23");
        assert_eq!(press(&mut grid, Step::Down, true), "23");
        // A plain key continues from the first cell of the range.
        press(&mut grid, Step::Home, true);
        assert_eq!(grid.selected_cell_count(), 4);
        assert_eq!(press(&mut grid, Step::Up, false), "13");
        assert!(grid.blocks.is_empty());

        // Pinned and hidden columns are walked as they are shown.
        let _ = grid.apply(GridAction::Pin(3, true));
        let _ = grid.apply(GridAction::Hide(0));
        assert_eq!(press(&mut grid, Step::Right, false), "11");
        assert_eq!(press(&mut grid, Step::Home, false), "13");

        // Whole rows move by rows, and sideways goes into their cells.
        click(&mut grid, keyboard::Modifiers::empty(), 0, None);
        assert_eq!(press(&mut grid, Step::Down, false), "13\t11\t");
        assert_eq!(press(&mut grid, Step::Up, true), "03\t01\t02\r\n13\t11\t");
        assert_eq!(press(&mut grid, Step::Left, true), "03\t01\t02\r\n13\t11\t");
        assert_eq!(press(&mut grid, Step::Right, false), "13");

        // An empty result has nowhere to go.
        assert_eq!(press(&mut ResultGrid::default(), Step::Down, false), "");
    }

    #[test]
    fn copy_selection_as_keeps_display_order_filters_and_hidden_columns() {
        use keyboard::Modifiers;
        let mut grid = wide_grid();
        assert_eq!(
            grid.selection_as(CopyFormat::Csv),
            Err("Click a cell or drag over cells, then copy the selection")
        );
        // Pinned c first, hidden a left out; dragged bottom-right to top-left.
        let _ = grid.apply(GridAction::Pin(2, true));
        let _ = grid.apply(GridAction::Hide(0));
        // Clicks name source columns: b is 1, c is 2.
        click(&mut grid, Modifiers::empty(), 1, Some(1));
        click(&mut grid, Modifiers::SHIFT, 0, Some(2));
        assert_eq!(
            grid.selection_as(CopyFormat::Csv).as_deref(),
            Ok("c,b\r\n02,01\r\n,11")
        );
        assert_eq!(
            grid.selection_as(CopyFormat::Json).as_deref(),
            Ok("[\n{\"c\":\"02\",\"b\":\"01\"},\n{\"c\":null,\"b\":\"11\"}\n]")
        );
        assert_eq!(
            grid.selection_as(CopyFormat::Markdown).as_deref(),
            Ok("| c | b |\n| --- | --- |\n| 02 | 01 |\n| *NULL* | 11 |")
        );
        // A single cell is a one-row block; a whole row is every visible column.
        click(&mut grid, Modifiers::empty(), 2, Some(1));
        assert_eq!(grid.selection_as(CopyFormat::Csv).as_deref(), Ok("b\r\n21"));
        click(&mut grid, Modifiers::empty(), 2, None);
        assert_eq!(
            grid.selection_as(CopyFormat::Csv).as_deref(),
            Ok("c,b,d\r\n22,21,23")
        );

        // Filtered and sorted rows copy in their visible order only.
        let view = Browse {
            column: Some(1),
            operator: castordb_core::browse::Operator::Less,
            value: "21".into(),
            sort: Some(Sort {
                column: 1,
                descending: true,
            }),
            ..Browse::default()
        };
        let _ = grid.apply_local(&view);
        assert_eq!(grid.visible_count(), 2);
        click(&mut grid, Modifiers::empty(), 0, Some(1));
        click(&mut grid, Modifiers::SHIFT, 1, Some(1));
        assert_eq!(grid.selection_as(CopyFormat::Csv).as_deref(), Ok("b\r\n11\r\n01"));
    }

    #[test]
    fn copy_selection_as_refuses_separate_ranges() {
        use keyboard::Modifiers;
        let mut grid = wide_grid();
        let refused = Err(
            "Copy selection as needs one rectangular range. Select a single range, or use Copy for separate ranges",
        );
        // Two cells with a gap between them.
        click(&mut grid, Modifiers::empty(), 0, Some(0));
        click(&mut grid, Modifiers::COMMAND, 2, Some(0));
        assert_eq!(grid.selection_as(CopyFormat::Json), refused);
        // An L shape spans a full rectangle but leaves a cell out.
        click(&mut grid, Modifiers::empty(), 0, Some(0));
        click(&mut grid, Modifiers::SHIFT, 1, Some(0));
        click(&mut grid, Modifiers::COMMAND, 1, Some(1));
        assert_eq!(grid.selected_cell_count(), 3);
        assert_eq!(grid.selection_as(CopyFormat::Csv), refused);
        // Touching blocks that fill a rectangle are fine.
        click(&mut grid, Modifiers::COMMAND, 0, Some(1));
        assert_eq!(
            grid.selection_as(CopyFormat::Csv).as_deref(),
            Ok("a,b\r\n00,01\r\n10,11")
        );
    }

    #[test]
    fn copy_selection_as_handles_null_empty_quotes_breaks_and_repeated_names() {
        let (columns, row) = tricky_row();
        let mut grid = ResultGrid::default();
        grid.append(Page {
            columns: Arc::from(columns),
            rows: vec![row.clone(), row],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        let _ = grid.apply(GridAction::Pressed(keyboard::Modifiers::empty()));
        let _ = grid.apply(GridAction::Click {
            position: 0,
            column: None,
        });
        let _ = grid.apply(GridAction::Pressed(keyboard::Modifiers::SHIFT));
        let _ = grid.apply(GridAction::Click {
            position: 1,
            column: None,
        });
        let record = "7,,NULL,\"\",\"a,\"\"b\"\" | *c*\r\nd\te\",0.5";
        assert_eq!(
            grid.selection_as(CopyFormat::Csv).unwrap(),
            format!("id,null,word,empty,messy,id\r\n{record}\r\n{record}")
        );
        let object =
            r#"{"id":7,"null":null,"word":"NULL","empty":"","messy":"a,\"b\" | *c*\r\nd\te","id_2":0.5}"#;
        assert_eq!(
            grid.selection_as(CopyFormat::Json).unwrap(),
            format!("[\n{object},\n{object}\n]")
        );
        let line = "| 7 | *NULL* | NULL |  | a,\"b\" \\| \\*c\\*<br>d\te | 0.5 |";
        assert_eq!(
            grid.selection_as(CopyFormat::Markdown).unwrap(),
            format!(
                "| id | null | word | empty | messy | id |\n| --- | --- | --- | --- | --- | --- |\n{line}\n{line}"
            )
        );
    }

    #[test]
    fn row_numbers_select_whole_rows_in_display_order() {
        use keyboard::Modifiers;
        let mut grid = wide_grid();
        let _ = grid.apply(GridAction::Pin(2, true));
        let _ = grid.apply(GridAction::Hide(0));
        click(&mut grid, Modifiers::empty(), 2, None);
        // Pinned c first, hidden a left out.
        assert_eq!(grid.selected_text(), Some(("22\t21\t23".into(), "Row".into())));
        click(&mut grid, Modifiers::SHIFT, 1, None);
        assert_eq!(
            grid.selected_text(),
            Some(("\t11\t13\r\n22\t21\t23".into(), "6 cells".into()))
        );
        assert!(grid.is_row_selected(1) && grid.is_row_selected(2) && !grid.is_row_selected(0));
        // Copy row as still copies the full record.
        assert!(grid
            .selected_row_as(CopyFormat::Csv)
            .unwrap()
            .starts_with("a,b,c,d"));
    }

    #[test]
    fn header_drags_reorder_and_plain_clicks_sort() {
        let mut grid = wide_grid();
        let _ = grid.apply(GridAction::HeaderPress(1));
        assert_eq!(grid.header_release(), Some(1));
        let _ = grid.apply(GridAction::HeaderPress(0));
        let _ = grid.apply(GridAction::HeaderHover(1));
        let _ = grid.apply(GridAction::HeaderHover(2));
        assert_eq!(grid.header_release(), None);
        assert_eq!(grid.layout.display(), [1, 2, 0, 3]);
        assert!(grid.layout_customized());
        // Leaving the header cancels a drag.
        let _ = grid.apply(GridAction::HeaderPress(3));
        let _ = grid.apply(GridAction::HeaderHover(1));
        let _ = grid.apply(GridAction::HeaderLeave);
        assert_eq!(grid.header_release(), None);
        assert_eq!(grid.layout.display(), [1, 2, 0, 3]);
        let _ = grid.apply(GridAction::ResetLayout);
        assert!(!grid.layout_customized());
        assert_eq!(grid.layout.display(), [0, 1, 2, 3]);
    }

    #[test]
    fn layout_survives_a_rerun_with_the_same_columns_only() {
        let mut grid = wide_grid();
        let columns = grid.columns.clone();
        let _ = grid.apply(GridAction::Hide(3));
        let _ = grid.apply(GridAction::Pin(1, true));
        let _ = grid.reset();
        grid.append(Page {
            columns,
            rows: vec![],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        assert_eq!(grid.layout.display(), [1, 0, 2]);
        assert_eq!(grid.hidden_columns(), 1);
        let _ = grid.reset();
        grid.append(Page {
            columns: Arc::from(vec![ColumnMeta {
                name: "other".into(),
                type_name: "TEXT".into(),
            }]),
            rows: vec![],
            done: true,
            rows_affected: None,
            ..castordb_core::Page::default()
        });
        assert_eq!(grid.layout.display(), [0]);
        assert!(!grid.layout_customized());
    }

    #[test]
    fn right_click_selects_its_target_and_opens_the_menu_there() {
        use keyboard::Modifiers;
        let mut grid = wide_grid();
        click(&mut grid, Modifiers::empty(), 0, Some(0));
        click(&mut grid, Modifiers::SHIFT, 1, Some(1));
        // Inside the selection: kept, so "Copy" copies all four cells.
        let _ = grid.apply(GridAction::Target(MenuTarget::Cell {
            position: 1,
            column: 0,
        }));
        let _ = grid.apply(GridAction::Menu(Point::new(40.0, 60.0)));
        assert_eq!(grid.selected_cell_count(), 4);
        assert_eq!(
            grid.menu,
            Some((
                MenuTarget::Cell {
                    position: 1,
                    column: 0
                },
                Point::new(40.0, 60.0)
            ))
        );
        let _ = grid.apply(GridAction::CloseMenu);
        assert!(!grid.menu_open());
        // Outside it: selects the clicked cell instead.
        let _ = grid.apply(GridAction::Target(MenuTarget::Cell {
            position: 2,
            column: 3,
        }));
        let _ = grid.apply(GridAction::Menu(Point::ORIGIN));
        assert_eq!(grid.selected_text().unwrap().0, "23");
        assert!(grid.menu_open());
        // A right-click outside any cell or header closes it.
        let _ = grid.apply(GridAction::Menu(Point::ORIGIN));
        assert!(!grid.menu_open());
        // Hiding a column clears blocks (their positions moved) and the menu.
        let _ = grid.apply(GridAction::Target(MenuTarget::Header(1)));
        let _ = grid.apply(GridAction::Menu(Point::ORIGIN));
        let _ = grid.apply(GridAction::Hide(1));
        assert!(!grid.menu_open() && grid.blocks.is_empty());
    }

    #[test]
    fn pinned_and_body_scrolling_stop_echoing_once_aligned() {
        let mut grid = wide_grid();
        grid.scroll_y = 120.0;
        assert!(!grid.follow_y(120.0));
        assert!(grid.follow_y(300.0));
        assert_eq!(grid.scroll_y, 300.0);
        assert!(!grid.follow_y(300.0));
    }
}
