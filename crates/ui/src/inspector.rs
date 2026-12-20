//! Read-only detail view for the current result selection.

use castordb_core::{ColumnMeta, Row, Value};
use iced::widget::text::{Span, Wrapping};
use iced::widget::{button, column, container, rich_text, row, scrollable, space, text, Column};
use iced::{Center, Color, Element, Fill, Font, Task};

use crate::app::Message;
use crate::design::{self as ui, Icon};
use crate::grid::Selection;
use crate::profiling::{self, Profile};

const SCROLL_ID: &str = "inspector-content";

#[derive(Debug, Default)]
pub struct Inspector {
    // Cache formatting once per selection rather than on every grid scroll.
    json: Option<Vec<Span<'static>>>,
    pub raw: bool,
    /// Statistics for the selected cell's column, instead of the cell itself.
    pub profile: Option<Profile>,
}

impl Inspector {
    pub fn new(selection: Option<Selection>, rows: &[Row]) -> Self {
        let json = match selection {
            Some(Selection::Cell { row, column }) => match rows.get(row).and_then(|r| r.get(column)) {
                Some(Value::Text(s)) => highlight_json(s),
                _ => None,
            },
            _ => None,
        };
        Self {
            json,
            raw: false,
            profile: None,
        }
    }

    pub fn scroll_top() -> Task<Message> {
        iced::widget::operation::scroll_to(SCROLL_ID, scrollable::AbsoluteOffset { x: 0.0, y: 0.0 })
    }

    pub fn view<'a>(
        &'a self,
        selection: Option<Selection>,
        columns: &'a [ColumnMeta],
        rows: &'a [Row],
    ) -> Element<'a, Message> {
        let mut header = row![
            Icon::Inspect.draw(16.0, ui::ACCENT),
            ui::heading("INSPECTOR"),
            space().width(Fill)
        ]
        .spacing(6)
        .align_y(Center);
        if selection.is_some() {
            header = header.push(ui::tool(Icon::Copy, "Copy original", Message::CopyCell));
        }
        let header = header.push(ui::tool(Icon::Close, "Close inspector", Message::ToggleInspector));
        let content = match (&self.profile, selection) {
            (Some(profile), _) => Some(profiling::view(profile)),
            (None, selection) => self.selection_details(selection, columns, rows),
        }
        .unwrap_or_else(|| {
            text("Select a cell or row number to see its contents.")
                .size(13)
                .color(ui::MUTED)
                .into()
        });
        let body = scrollable(container(content).padding(14).width(Fill))
            .id(SCROLL_ID)
            .height(Fill)
            .width(Fill);
        container(column![
            container(header).padding([0, 12]).height(44).align_y(Center),
            ui::divider(),
            body
        ])
        .style(ui::surface(ui::PANEL))
        .height(Fill)
        .width(Fill)
        .into()
    }

    fn selection_details<'a>(
        &'a self,
        selection: Option<Selection>,
        columns: &'a [ColumnMeta],
        rows: &'a [Row],
    ) -> Option<Element<'a, Message>> {
        match selection {
            Some(Selection::Row(index)) => rows.get(index).map(|values| row_details(index, columns, values)),
            Some(Selection::Cell { row, column }) => columns
                .get(column)
                .zip(rows.get(row).and_then(|r| r.get(column)))
                .map(|(meta, value)| self.cell_details(row, meta, value)),
            None => None,
        }
    }

    fn cell_details<'a>(
        &'a self,
        index: usize,
        meta: &'a ColumnMeta,
        value: &'a Value,
    ) -> Element<'a, Message> {
        let mut tools = row![
            ui::action(
                Icon::Table,
                "View row",
                Message::GridSelect(Selection::Row(index))
            ),
            ui::action(Icon::Chart, "Profile column", Message::InspectorProfile(true)),
            space().width(Fill)
        ]
        .spacing(6)
        .align_y(Center);
        if self.json.is_some() {
            for (label, raw) in [("JSON", false), ("Raw", true)] {
                tools = tools.push(
                    button(text(label).size(12))
                        .padding([5, 8])
                        .style(if raw == self.raw { ui::selected } else { ui::quiet })
                        .on_press(Message::InspectorRaw(raw)),
                );
            }
        }
        let body: Element<'a, Message> = match &self.json {
            Some(spans) if !self.raw => rich_text(spans.as_slice())
                .size(13)
                .font(Font::MONOSPACE)
                .width(Fill)
                .wrapping(Wrapping::WordOrGlyph)
                .line_height(text::LineHeight::Relative(1.5))
                .into(),
            _ => {
                let (s, color) = match value {
                    Value::Null => ("NULL".into(), iced::color!(0xc9aedc)),
                    Value::Text(s) if s.is_empty() => ("Empty string".into(), ui::MUTED),
                    _ => (value.to_text(), ui::TEXT),
                };
                text(s)
                    .size(13)
                    .font(Font::MONOSPACE)
                    .color(color)
                    .width(Fill)
                    .wrapping(Wrapping::WordOrGlyph)
                    .line_height(text::LineHeight::Relative(1.5))
                    .into()
            }
        };
        column![
            tools,
            field_name(meta, value),
            container(body)
                .style(ui::frame(ui::BASE, ui::LINE))
                .padding(12)
                .width(Fill),
        ]
        .spacing(10)
        .into()
    }
}

// SQLite reports NULL metadata for expressions even when a value is present.
fn field_type<'a>(meta: &'a ColumnMeta, value: &Value) -> &'a str {
    if !meta.type_name.eq_ignore_ascii_case("null") && !meta.type_name.is_empty() {
        return &meta.type_name;
    }
    match value {
        Value::Text(_) => "text",
        Value::Int(_) => "integer",
        Value::Float(_) => "real",
        Value::Bool(_) => "boolean",
        Value::Bytes(_) => "blob",
        Value::Null => "null",
    }
}

fn field_name<'a>(meta: &'a ColumnMeta, value: &Value) -> Element<'a, Message> {
    row![
        text(&meta.name)
            .size(13)
            .font(ui::BOLD)
            .color(ui::TEXT)
            .wrapping(Wrapping::WordOrGlyph)
            .width(Fill),
        text(field_type(meta, value).to_lowercase())
            .size(12)
            .color(ui::MUTED)
            .wrapping(Wrapping::WordOrGlyph)
    ]
    .spacing(6)
    .align_y(Center)
    .into()
}

fn row_details<'a>(index: usize, columns: &'a [ColumnMeta], values: &'a Row) -> Element<'a, Message> {
    let mut fields = Column::new().spacing(5).push(
        text(format!("Row  ·  {} fields", values.len()))
            .size(13)
            .color(ui::SOFT),
    );
    for (column, (meta, value)) in columns.iter().zip(values).enumerate() {
        let preview = match value {
            Value::Text(s) if s.is_empty() => "Empty string".into(),
            _ => value.preview(120),
        };
        let color = if value.is_null() {
            iced::color!(0xc9aedc)
        } else {
            ui::ACCENT
        };
        let field = column![
            field_name(meta, value),
            text(preview)
                .size(13)
                .font(Font::MONOSPACE)
                .color(color)
                .wrapping(Wrapping::WordOrGlyph),
        ]
        .spacing(4);
        fields = fields.push(
            button(field)
                .padding(9)
                .width(Fill)
                .style(ui::secondary)
                .on_press(Message::GridSelect(Selection::Cell { row: index, column })),
        );
    }
    fields.into()
}

// Validate first, then indent the original tokens. Deserializing through a map
// would reorder keys, drop duplicates and round high-precision numbers.
// Bound highlighting work on the UI thread. Raw content is always available.
fn highlight_json(source: &str) -> Option<Vec<Span<'static>>> {
    if source.len() > 256 * 1024 || !source.trim_start().starts_with(['{', '[']) {
        return None;
    }
    serde_json::from_str::<serde::de::IgnoredAny>(source).ok()?;
    let mut spans = Vec::new();
    let mut depth = 0usize;
    let mut previous = b' ';
    let mut rest = source.trim();
    while !rest.is_empty() {
        if spans.len() >= 16_384 || depth > 128 {
            return None;
        }
        let first = rest.as_bytes()[0];
        let end = match first {
            b'"' => {
                let mut bytes = rest.bytes().enumerate().skip(1);
                loop {
                    match bytes.next()? {
                        (i, b'"') => break i + 1,
                        (_, b'\\') => {
                            bytes.next()?;
                        }
                        _ => {}
                    }
                }
            }
            b'{' | b'}' | b'[' | b']' | b',' | b':' => 1,
            _ => rest
                .find([',', '}', ']', ' ', '\t', '\n', '\r'])
                .unwrap_or(rest.len()),
        };
        let (token, tail) = rest.split_at(end);
        rest = tail.trim_start();
        let closing = matches!(first, b']' | b'}');
        let opened = matches!(previous, b'[' | b'{');
        if closing {
            depth = depth.checked_sub(1)?;
        }
        let mut fragment = String::new();
        if previous == b',' || opened != closing {
            fragment.push('\n');
            fragment.push_str(&"  ".repeat(depth));
        } else if previous == b':' {
            fragment.push(' ');
        }
        let color: Color = match first {
            b'{' | b'[' => {
                depth += 1;
                ui::SOFT
            }
            b']' | b'}' | b',' | b':' => ui::SOFT,
            b'"' if rest.starts_with(':') => ui::BLUE,
            b'"' => ui::ACCENT,
            b't' | b'f' | b'n' => iced::color!(0xc9aedc),
            _ => ui::ORANGE,
        };
        fragment.push_str(token);
        spans.push(Span::new(fragment).color(color));
        previous = first;
    }
    Some(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_expression_types_follow_each_value_without_overriding_declared_types() {
        let mut meta = ColumnMeta {
            name: "result".into(),
            type_name: "NULL".into(),
        };
        assert_eq!(field_type(&meta, &Value::Text(String::new())), "text");
        assert_eq!(field_type(&meta, &Value::Null), "null");
        assert_eq!(field_type(&meta, &Value::Bytes(vec![0xff])), "blob");
        meta.type_name = "JSONB".into();
        assert_eq!(field_type(&meta, &Value::Text("{}".into())), "JSONB");
    }

    #[test]
    fn formatted_json_keeps_order_escapes_duplicates_and_number_precision() {
        let json = r#" {"z":"café \" } , : \\","a":[null,false,1.23000000000000000001],"a":{}} "#;
        let spans = highlight_json(json).unwrap();
        let formatted = spans.iter().map(|s| s.text.as_ref()).collect::<String>();
        assert_eq!(
            formatted,
            r#"{
  "z": "café \" } , : \\",
  "a": [
    null,
    false,
    1.23000000000000000001
  ],
  "a": {}
}"#
        );
        assert_eq!(spans[1].color, Some(ui::BLUE));
        assert_eq!(spans[3].color, Some(ui::ACCENT));
        assert!(spans.iter().any(|s| s.color == Some(ui::ORANGE)));
    }

    #[test]
    fn plain_invalid_and_oversized_values_fall_back_to_original_text() {
        for value in [
            "",
            "abc",
            "13",
            "NULL",
            "[] trailing",
            r#"{"x":}"#,
            "[1,2,]",
            r#"["abc\""#,
        ] {
            assert!(highlight_json(value).is_none());
        }
        let large = format!(r#"["{}"]"#, "x".repeat(256 * 1024));
        assert!(highlight_json(&large).is_none());
        assert!(highlight_json(" [[],{}] ").is_some());
    }
}
