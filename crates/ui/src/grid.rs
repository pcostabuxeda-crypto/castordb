//! Virtualised result grid.
//!
//! Rows have a fixed height, so the grid only builds widgets for the rows
//! inside the viewport (plus a small overscan) and replaces everything above
//! and below with two empty spacers of the right height. Rendering cost is
//! therefore independent of how many rows are loaded.

use std::sync::Arc;

use castordb_core::{ColumnMeta, Page, Row as DataRow};
use iced::alignment::Vertical;
use iced::font::{Style, Weight};
use iced::widget::operation::scroll_to;
use iced::widget::scrollable::{AbsoluteOffset, Direction, Scrollbar, Viewport};
use iced::widget::text::Wrapping;
use iced::widget::{column, container, mouse_area, space, text, Column, Id, Row, Scrollable};
use iced::{Border, Element, Fill, Font, Task, Theme};

use crate::app::Message;

const ROW_HEIGHT: f32 = 24.0;
const HEADER_HEIGHT: f32 = 38.0;
const ROW_NUMBER_WIDTH: f32 = 60.0;
const OVERSCAN_ROWS: usize = 8;
/// Characters shown per cell; the full value is still copied to the clipboard.
const PREVIEW_CHARS: usize = 120;
/// Start fetching the next page when fewer rows than this remain below the viewport.
const PREFETCH_ROWS: usize = 100;
const MIN_COLUMN_WIDTH: f32 = 64.0;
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
    /// Shared so that a CSV export can read the loaded rows without copying.
    rows: Arc<Vec<DataRow>>,
    has_more: bool,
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
            rows: Arc::new(Vec::new()),
            has_more: false,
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
            self.widths = column_widths(&page.columns, &page.rows);
            self.columns = page.columns;
        }
        if !page.rows.is_empty() {
            // Only clones if an export is still reading the previous rows.
            Arc::make_mut(&mut self.rows).extend(page.rows);
        }
        self.has_more = !page.done;
        self.loading = false;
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
        if self.rows.len().saturating_sub(last_visible) <= PREFETCH_ROWS {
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

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    fn visible_range(&self) -> (usize, usize) {
        let first = (self.scroll_y / ROW_HEIGHT).floor().max(0.0) as usize;
        let count = (self.viewport_height / ROW_HEIGHT).ceil().max(0.0) as usize;
        let start = first.saturating_sub(OVERSCAN_ROWS).min(self.rows.len());
        let end = (first + count + OVERSCAN_ROWS).min(self.rows.len());
        (start, end)
    }

    pub fn view(&self) -> Element<'_, Message> {
        if self.columns.is_empty() {
            return container(text("No result set").size(13))
                .padding(12)
                .width(Fill)
                .height(Fill)
                .into();
        }

        let total_width = ROW_NUMBER_WIDTH + self.widths.iter().sum::<f32>();

        let header = self
            .columns
            .iter()
            .zip(&self.widths)
            .fold(
                Row::new().push(header_cell("#", "", ROW_NUMBER_WIDTH)),
                |row, (column, width)| row.push(header_cell(&column.name, &column.type_name, *width)),
            )
            .width(total_width)
            .height(HEADER_HEIGHT);
        // The header lives in its own (scrollbar-less) horizontal scrollable,
        // kept in sync with the body, so it stays visible while scrolling down.
        let header = Scrollable::new(header)
            .id(header_id())
            .direction(Direction::Horizontal(Scrollbar::new().width(0).scroller_width(0)));

        let (start, end) = self.visible_range();
        let mut body = Column::new()
            .width(total_width)
            .push(space().height(start as f32 * ROW_HEIGHT));
        for index in start..end {
            body = body.push(self.row_view(index));
        }
        body = body.push(space().height((self.rows.len() - end) as f32 * ROW_HEIGHT));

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

    fn row_view(&self, index: usize) -> Element<'_, Message> {
        let Some(values) = self.rows.get(index) else {
            return space().height(ROW_HEIGHT).into();
        };
        let striped = index % 2 == 1;
        let row_selected = self.selected == Some(Selection::Row(index));
        let number = mouse_area(cell(
            text((index + 1).to_string()).size(12),
            ROW_NUMBER_WIDTH,
            if row_selected {
                CellStyle::Selected
            } else {
                CellStyle::RowNumber
            },
        ))
        .on_press(Message::GridSelect(Selection::Row(index)));
        values
            .iter()
            .zip(&self.widths)
            .enumerate()
            .fold(Row::new().push(number), |row, (column, (value, width))| {
                let selection = Selection::Cell { row: index, column };
                let style = if row_selected || self.selected == Some(selection) {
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
                row.push(mouse_area(cell(content, *width, style)).on_press(Message::GridSelect(selection)))
            })
            .height(ROW_HEIGHT)
            .into()
    }
}

#[derive(Debug, Clone, Copy)]
enum CellStyle {
    Normal { striped: bool },
    Null,
    Selected,
    RowNumber,
}

fn cell<'a>(content: impl Into<Element<'a, Message>>, width: f32, style: CellStyle) -> Element<'a, Message> {
    container(content)
        .width(width)
        .height(ROW_HEIGHT)
        .padding([0, 6])
        .align_y(Vertical::Center)
        .clip(true)
        .style(move |theme: &Theme| {
            let palette = theme.extended_palette();
            let stripe = palette.background.weak.color.scale_alpha(0.35);
            let (background, text_color) = match style {
                CellStyle::Normal { striped } => (striped.then_some(stripe), None),
                // NULL: muted italic text on a faint tint, never mistaken for the string "NULL".
                CellStyle::Null => (
                    Some(palette.secondary.weak.color.scale_alpha(0.25)),
                    Some(palette.background.strong.color),
                ),
                CellStyle::Selected => (Some(palette.primary.weak.color), Some(palette.primary.weak.text)),
                CellStyle::RowNumber => (
                    Some(palette.background.weak.color),
                    Some(palette.background.strong.text),
                ),
            };
            container::Style {
                background: background.map(Into::into),
                text_color,
                border: Border {
                    color: palette.background.weak.color,
                    width: 0.5,
                    radius: 0.0.into(),
                },
                ..container::Style::default()
            }
        })
        .into()
}

fn header_cell<'a>(name: &'a str, type_name: &'a str, width: f32) -> Element<'a, Message> {
    container(
        column![
            text(name).size(13).font(BOLD).wrapping(Wrapping::None),
            text(type_name.to_lowercase()).size(10).wrapping(Wrapping::None),
        ]
        .spacing(1),
    )
    .width(width)
    .height(HEADER_HEIGHT)
    .padding([2, 6])
    .align_y(Vertical::Center)
    .clip(true)
    .style(|theme: &Theme| {
        let palette = theme.extended_palette();
        container::Style {
            background: Some(palette.background.weak.color.into()),
            border: Border {
                color: palette.background.strong.color,
                width: 0.5,
                radius: 0.0.into(),
            },
            ..container::Style::default()
        }
    })
    .into()
}

/// Estimates a width per column from its header and a sample of rows.
fn column_widths(columns: &[ColumnMeta], rows: &[DataRow]) -> Vec<f32> {
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let header_chars = column.name.chars().count().max(column.type_name.chars().count());
            let widest = rows
                .iter()
                .take(WIDTH_SAMPLE_ROWS)
                .filter_map(|row| row.get(index))
                .map(|value| value.preview(PREVIEW_CHARS).chars().count())
                .fold(header_chars, usize::max);
            (widest as f32 * CHAR_WIDTH + 16.0).clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use castordb_core::Value;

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
}
