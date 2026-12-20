//! Virtualised result grid.
//!
//! Rows have a fixed height, so the grid only builds widgets for the rows
//! inside the viewport (plus a small overscan) and replaces everything above
//! and below with two empty spacers of the right height. Rendering cost is
//! therefore independent of how many rows are loaded.

mod grip;

use std::sync::Arc;

use castordb_core::browse::{Browse, Sort};
use castordb_core::{ColumnMeta, Page, Row as DataRow};
use iced::alignment::Vertical;
use iced::font::{Style, Weight};
use iced::widget::operation::scroll_to;
use iced::widget::scrollable::{AbsoluteOffset, Direction, Scrollbar, Viewport};
use iced::widget::text::Wrapping;
use iced::widget::{column, container, mouse_area, space, text, Column, Id, Row, Scrollable};
use iced::{Border, Element, Fill, Font, Task};

use crate::app::Message;
use crate::design as ui;
use crate::editing::{self, Editing, Target};
use crate::filters::{self, Action};
use crate::inspector::Inspector;
use crate::profiling::Profile;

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
}

impl CopyFormat {
    pub const ALL: [Self; 3] = [Self::Json, Self::Csv, Self::Markdown];
}

impl std::fmt::Display for CopyFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Json => "JSON",
            Self::Csv => "CSV",
            Self::Markdown => "Markdown",
        })
    }
}

/// One row with its column names: a JSON object, a CSV header and record, or
/// a Markdown table. NULL stays distinct from the text "NULL" and from "".
fn format_row(format: CopyFormat, columns: &[ColumnMeta], row: &DataRow) -> Option<String> {
    let names = || columns.iter().map(|column| column.name.as_str());
    match format {
        CopyFormat::Json => castordb_core::export::json_object(columns, row).ok(),
        CopyFormat::Csv => {
            let header: Vec<_> = names().map(csv_text).collect();
            let record: Vec<_> = row
                .iter()
                .map(|value| {
                    // Unquoted empty is NULL, quoted empty ("") is an empty string.
                    if value.is_null() {
                        String::new()
                    } else {
                        csv_text(&value.to_text())
                    }
                })
                .collect();
            Some(format!("{}\r\n{}", header.join(","), record.join(",")))
        }
        CopyFormat::Markdown => {
            let line = |cells: Vec<String>| format!("| {} |", cells.join(" | "));
            let header = line(names().map(markdown_text).collect());
            let rule = line(columns.iter().map(|_| "---".to_owned()).collect());
            let record = line(
                row.iter()
                    .map(|value| {
                        if value.is_null() {
                            "*NULL*".to_owned()
                        } else {
                            markdown_text(&value.to_text())
                        }
                    })
                    .collect(),
            );
            Some(format!("{header}\n{rule}\n{record}"))
        }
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
fn markdown_text(value: &str) -> String {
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

fn body_id() -> Id {
    Id::new("result-grid-body")
}

#[derive(Debug)]
pub struct ResultGrid {
    columns: Arc<[ColumnMeta]>,
    widths: Vec<f32>,
    manual: Option<(Arc<[ColumnMeta]>, Vec<f32>)>,
    inspector: Option<Inspector>,
    /// Shared so that a CSV export can read the loaded rows without copying.
    rows: Arc<Vec<DataRow>>,
    local: Option<(Browse, Vec<usize>)>,
    has_more: bool,
    /// False until the grid itself receives the last page. An export can
    /// drain the cursor without loading the remaining rows into the grid.
    complete: bool,
    loading: bool,
    scroll_x: f32,
    scroll_y: f32,
    viewport_height: f32,
    selected: Option<Selection>,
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
        }
    }
}

impl ResultGrid {
    /// Clears the grid for a new query and scrolls back to the top-left corner.
    pub fn reset(&mut self) -> Task<Message> {
        *self = Self {
            viewport_height: self.viewport_height,
            manual: self.manual.take(),
            loading: true,
            ..Self::default()
        };
        Task::batch([
            scroll_to(body_id(), AbsoluteOffset { x: 0.0, y: 0.0 }),
            scroll_to(header_id(), AbsoluteOffset { x: 0.0, y: 0.0 }),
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
            self.widths = column_widths(&page.columns, &page.rows);
            self.columns = page.columns;
        }
        if !page.rows.is_empty() {
            // Only clones if an export is still reading the previous rows.
            Arc::make_mut(&mut self.rows).extend(page.rows);
            if let Some((view, indices)) = &mut self.local {
                *indices = filters::project(&self.rows, view);
            }
        }
        self.has_more = !page.done;
        self.complete = page.done;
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
            .then(|| (view.clone(), filters::project(&self.rows, view)));
        self.selected = None;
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

    /// Called when the query cursor was fully consumed elsewhere (CSV export).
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
        ])
    }

    /// Updates the virtual window and keeps the sticky header aligned.
    pub fn on_scroll(&mut self, viewport: Viewport) -> Task<Message> {
        let offset = viewport.absolute_offset();
        self.scroll_y = offset.y;
        self.viewport_height = viewport.bounds().height;
        if (offset.x - self.scroll_x).abs() > f32::EPSILON {
            self.scroll_x = offset.x;
            // Only the horizontal offset is synchronised; `None` leaves y alone.
            scroll_to(
                header_id(),
                AbsoluteOffset {
                    x: Some(offset.x),
                    y: None,
                },
            )
        } else {
            Task::none()
        }
    }

    pub fn select(&mut self, selection: Selection) {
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

    /// Text for the clipboard: a cell's full value, or a row as
    /// tab-separated values (pastes into spreadsheet cells), plus what was copied.
    pub fn selected_text(&self) -> Option<(String, &'static str)> {
        match self.selected? {
            Selection::Cell { row, column } => {
                let value = self.rows.get(row)?.get(column)?;
                Some((value.to_text().into_owned(), "Cell"))
            }
            Selection::Row(row) => {
                let values = self.rows.get(row)?;
                let fields: Vec<_> = values.iter().map(|value| tsv_field(&value.to_text())).collect();
                Some((fields.join("\t"), "Row"))
            }
        }
    }

    /// The row of the selected cell or row, with its column names, in `format`.
    pub fn selected_row_as(&self, format: CopyFormat) -> Option<String> {
        let (Selection::Cell { row, .. } | Selection::Row(row)) = self.selected?;
        format_row(format, &self.columns, self.rows.get(row)?)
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
        iced::widget::responsive(move |size| {
            // Keep the grid at the same widget-tree position when toggling
            // the inspector, preserving the virtual viewport and sticky header.
            let detail = if self.inspecting() {
                (size.width * 0.36).clamp(246.0, 480.0)
            } else {
                0.0
            };
            let grid = self.view_at_width((size.width - detail).max(0.0), sort, None);
            let mut layout = iced::widget::row![container(grid).width(Fill).height(Fill).clip(true)];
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
        })
        .into()
    }

    /// The grid in table-edit mode: no inspector, double-click edits.
    pub fn edit_view<'a>(&'a self, editing: &'a Editing) -> Element<'a, Message> {
        iced::widget::responsive(move |size| self.view_at_width(size.width, None, Some(editing))).into()
    }

    fn view_at_width<'a>(
        &'a self,
        available: f32,
        sort: Option<Sort>,
        editing: Option<&'a Editing>,
    ) -> Element<'a, Message> {
        let natural = ROW_NUMBER_WIDTH + self.widths().iter().sum::<f32>();
        let extra = if self.manual.is_some() {
            0.0
        } else {
            (available - natural).max(0.0) / self.widths.len().max(1) as f32
        };
        let total_width = natural.max(available);

        let header = self
            .columns
            .iter()
            .zip(self.widths())
            .enumerate()
            .fold(
                Row::new().push(header_cell("#", "", ROW_NUMBER_WIDTH)),
                |row, (index, (column, width))| {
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
                        return row.push(header_cell(label, kind, width + extra));
                    }
                    row.push(
                        mouse_area(header_cell(label, kind, width + extra - grip::WIDTH))
                            .interaction(iced::mouse::Interaction::Pointer)
                            .on_press(Message::Filter(Action::Sort(index))),
                    )
                    .push(grip::grip(index, width + extra, extra))
                },
            )
            .width(total_width)
            .height(HEADER_HEIGHT);
        // The header lives in its own (scrollbar-less) horizontal scrollable,
        // kept in sync with the body, so it stays visible while scrolling down.
        let header = Scrollable::new(header)
            .id(header_id())
            .direction(Direction::Horizontal(Scrollbar::new().width(0).scroller_width(0)));

        if self.visible_count() == 0 {
            let empty = container(text("No rows to display").size(14).color(ui::MUTED)).center(Fill);
            return column![header, empty].into();
        }
        let (start, end) = self.visible_range();
        let mut body = Column::new()
            .width(total_width)
            .push(space().height(start as f32 * ROW_HEIGHT));
        for index in start..end {
            body = body.push(self.row_view(index, extra, editing));
        }
        body = body.push(space().height((self.visible_count() - end) as f32 * ROW_HEIGHT));

        let body = Scrollable::new(body)
            .id(body_id())
            .direction(Direction::Both {
                vertical: Scrollbar::default(),
                horizontal: Scrollbar::default(),
            })
            .on_scroll(Message::GridScrolled)
            .width(Fill)
            .height(Fill);

        column![header, body].into()
    }

    fn row_view<'a>(
        &'a self,
        position: usize,
        extra: f32,
        editing: Option<&'a Editing>,
    ) -> Element<'a, Message> {
        let index = self.source_index(position);
        let Some(values) = self.rows.get(index) else {
            return space().height(ROW_HEIGHT).into();
        };
        let striped = position % 2 == 1;
        let row_selected = self.selected == Some(Selection::Row(index));
        let number = mouse_area(cell(
            text((position + 1).to_string()).size(12),
            ROW_NUMBER_WIDTH,
            if row_selected {
                CellStyle::Selected
            } else {
                CellStyle::RowNumber
            },
        ))
        .on_press(Message::GridSelect(Selection::Row(index)));
        // In table-edit mode a double-click edits; the inspector is for browsing.
        let number = if editing.is_some() {
            number
        } else {
            number.on_double_click(Message::OpenInspector)
        };
        values
            .iter()
            .zip(self.widths())
            .enumerate()
            .fold(Row::new().push(number), |row, (column, (value, width))| {
                let selection = Selection::Cell { row: index, column };
                let change = editing.and_then(|e| e.changed(index, column));
                let value = change.unwrap_or(value);
                let style = if editing.is_some_and(|e| e.deleted(index)) {
                    CellStyle::Deleted
                } else if change.is_some() {
                    CellStyle::Pending
                } else if row_selected || self.selected == Some(selection) {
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
                let area =
                    mouse_area(cell(content, width + extra, style)).on_press(Message::GridSelect(selection));
                if editing.is_some() {
                    row.push(area.on_double_click(Message::Edit(editing::Action::Select(
                        Target::Existing(index),
                        column,
                    ))))
                } else {
                    row.push(area.on_double_click(Message::OpenInspector))
                }
            })
            .height(ROW_HEIGHT)
            .into()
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
                CellStyle::Null => (iced::color!(0x242332), iced::color!(0xc9aedc)),
                CellStyle::Selected => (ui::TINT, ui::ACCENT),
                CellStyle::Pending => (iced::color!(0x3e3027), ui::ORANGE),
                CellStyle::Deleted => (iced::color!(0x41232f), ui::RED),
                CellStyle::RowNumber => (ui::PANEL, ui::MUTED),
            };
            container::Style {
                background: Some(background.into()),
                text_color: Some(text_color),
                border: Border {
                    color: if matches!(style, CellStyle::Selected) {
                        ui::ACCENT
                    } else {
                        ui::LINE
                    },
                    width: 0.5,
                    radius: 0.0.into(),
                },
                ..container::Style::default()
            }
        })
        .into()
}

fn header_cell(name: impl Into<String>, type_name: &str, width: f32) -> Element<'static, Message> {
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
    .style(|_| container::Style {
        background: Some(ui::RAISED.into()),
        border: Border {
            color: ui::LINE,
            width: 0.5,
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
        assert_eq!(grid.local.as_ref().unwrap().1, [1, 0]);
        grid.select(Selection::Cell { row: 1, column: 0 });
        grid.append(Page {
            columns: grid.columns.clone(),
            rows: vec![vec![Value::Int(1), Value::Text("blue".into())]],
            done: true,
            rows_affected: None,
        });
        assert_eq!(grid.local.as_ref().unwrap().1, [3, 1, 0]);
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
        assert_eq!(grid.selected_text(), Some(("plain".into(), "Cell")));

        grid.select(Selection::Row(1));
        // NULL copies as an empty field.
        assert_eq!(grid.selected_text(), Some(("2\t".into(), "Row")));

        grid.select(Selection::Row(2));
        assert_eq!(
            grid.selected_text(),
            Some(("3\t\"tab\there, \"\"quoted\"\"\nnext line\"".into(), "Row"))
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
        assert_eq!(grid.selected_text(), Some(("2".into(), "Cell")));
        grid.select(Selection::Row(0));
        assert_eq!(
            grid.selected_row_as(CopyFormat::Csv).as_deref(),
            Some("id,note\r\n1,one")
        );
    }
}
