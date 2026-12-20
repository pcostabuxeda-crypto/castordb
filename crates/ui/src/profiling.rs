//! Column profiling: summary statistics for one result column, computed from
//! the rows the grid has loaded (after local filters), shown in the inspector.

use std::collections::HashMap;

use castordb_core::{ColumnMeta, Value};
use iced::widget::text::Wrapping;
use iced::widget::{column, container, row, space, text, Column};
use iced::{Center, Color, Element, Fill, FillPortion, Font};

use crate::app::Message;
use crate::design::{self as ui, Icon};

/// How many of the most frequent values the panel lists.
const TOP_VALUES: usize = 8;
const NULL_COLOR: Color = iced::color!(0xc9aedc);

#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub column: usize,
    pub name: String,
    pub type_name: String,
    /// Rows analyzed: the loaded rows that pass the local filter.
    pub rows: usize,
    pub nulls: usize,
    /// Distinct non-NULL values.
    pub distinct: usize,
    pub empty: usize,
    pub summary: Summary,
    /// Most frequent non-NULL values with their counts, most frequent first.
    pub top: Vec<(String, usize)>,
    /// More rows exist on the server than were loaded into the grid.
    pub partial: bool,
    /// A local filter limited the rows analyzed.
    pub filtered: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Summary {
    /// Every non-NULL value is a number (or text that reads as one, like a
    /// PostgreSQL `numeric`). Min and max keep the original text.
    Numeric {
        min: String,
        max: String,
        mean: f64,
    },
    /// Text in byte order, which also orders ISO dates and timestamps.
    Text {
        min: String,
        max: String,
        mean_length: f64,
    },
    None,
}

/// Distinct-value key that borrows from the rows instead of cloning them.
#[derive(PartialEq, Eq, Hash)]
enum Key<'a> {
    Bool(bool),
    Int(i64),
    Float(u64),
    Text(&'a str),
    Bytes(&'a [u8]),
}

impl<'a> Key<'a> {
    fn of(value: &'a Value) -> Option<Self> {
        Some(match value {
            Value::Null => return None,
            Value::Bool(b) => Self::Bool(*b),
            Value::Int(i) => Self::Int(*i),
            // -0.0 and 0.0 are one value; every NaN counts as the same one.
            Value::Float(f) if *f == 0.0 => Self::Float(0),
            Value::Float(f) if f.is_nan() => Self::Float(u64::MAX),
            Value::Float(f) => Self::Float(f.to_bits()),
            Value::Text(s) => Self::Text(s),
            Value::Bytes(b) => Self::Bytes(b),
        })
    }
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) if f.is_finite() => Some(*f),
        Value::Text(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

impl Profile {
    pub fn new<'a>(
        column: usize,
        meta: &ColumnMeta,
        rows: impl IntoIterator<Item = &'a castordb_core::Row>,
        partial: bool,
        filtered: bool,
    ) -> Self {
        let mut counts: HashMap<Key<'_>, (usize, &Value)> = HashMap::new();
        let (mut analyzed, mut nulls, mut empty) = (0, 0, 0);
        let mut numeric = true;
        let (mut sum, mut low, mut high) = (0.0, None::<(f64, &Value)>, None::<(f64, &Value)>);
        let mut text = true;
        let (mut chars, mut first, mut last) = (0usize, None::<&str>, None::<&str>);
        for value in rows.into_iter().filter_map(|row| row.get(column)) {
            analyzed += 1;
            let Some(key) = Key::of(value) else {
                nulls += 1;
                continue;
            };
            counts.entry(key).or_insert((0, value)).0 += 1;
            if numeric {
                match number(value) {
                    Some(n) => {
                        sum += n;
                        if low.is_none_or(|(l, _)| n < l) {
                            low = Some((n, value));
                        }
                        if high.is_none_or(|(h, _)| n > h) {
                            high = Some((n, value));
                        }
                    }
                    None => numeric = false,
                }
            }
            match value {
                Value::Text(s) if text => {
                    empty += usize::from(s.is_empty());
                    chars += s.chars().count();
                    first = Some(first.map_or(s.as_str(), |f| f.min(s.as_str())));
                    last = Some(last.map_or(s.as_str(), |l| l.max(s.as_str())));
                }
                _ => text = false,
            }
        }
        let present = analyzed - nulls;
        let summary = match (low, high, first, last) {
            (Some((_, min)), Some((_, max)), _, _) if numeric => Summary::Numeric {
                min: min.to_text().into_owned(),
                max: max.to_text().into_owned(),
                mean: sum / present as f64,
            },
            (_, _, Some(min), Some(max)) if text => Summary::Text {
                min: min.to_owned(),
                max: max.to_owned(),
                mean_length: chars as f64 / present as f64,
            },
            _ => Summary::None,
        };
        let distinct = counts.len();
        let mut top: Vec<(String, usize)> = counts
            .into_values()
            .map(|(count, value)| (label(value), count))
            .collect();
        // Most frequent first; ties in a stable, readable order.
        top.sort_unstable_by(|(a, x), (b, y)| y.cmp(x).then_with(|| a.cmp(b)));
        top.truncate(TOP_VALUES);
        Self {
            column,
            name: meta.name.clone(),
            type_name: meta.type_name.to_lowercase(),
            rows: analyzed,
            nulls,
            distinct,
            empty,
            summary,
            top,
            partial,
            filtered,
        }
    }
}

fn label(value: &Value) -> String {
    match value {
        Value::Text(s) if s.is_empty() => "Empty string".into(),
        _ => value.preview(80).into_owned(),
    }
}

/// `1234567` → `1,234,567`.
pub fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Share of `part` in `whole` as a short percentage: `25%`, `0.4%`, `<0.1%`.
pub fn percent(part: usize, whole: usize) -> String {
    if whole == 0 || part == 0 {
        return "0%".into();
    }
    let p = part as f64 * 100.0 / whole as f64;
    if part == whole {
        "100%".into()
    } else if p < 0.1 {
        "<0.1%".into()
    } else if p < 10.0 {
        trim(format!("{p:.1}")) + "%"
    } else {
        format!("{}%", p.round().min(99.0))
    }
}

/// Up to two decimals, without trailing zeros: `12.5`, `3`, `-0.07`.
fn decimal(value: f64) -> String {
    trim(format!("{value:.2}"))
}

fn trim(s: String) -> String {
    if s.contains('.') {
        let s = s.trim_end_matches('0').trim_end_matches('.');
        if s == "-0" {
            "0".into()
        } else {
            s.into()
        }
    } else {
        s
    }
}

pub fn view(profile: &Profile) -> Element<'_, Message> {
    let header = row![
        column![
            text(&profile.name)
                .size(15)
                .font(ui::BOLD)
                .color(ui::TEXT)
                .wrapping(Wrapping::WordOrGlyph),
            text(if profile.type_name.is_empty() || profile.type_name == "null" {
                "Column profile".to_owned()
            } else {
                format!("Column profile  ·  {}", profile.type_name)
            })
            .size(12)
            .color(ui::MUTED),
        ]
        .spacing(2)
        .width(Fill),
        ui::action(Icon::Table, "Value", Message::InspectorProfile(false)),
    ]
    .spacing(8)
    .align_y(Center);

    let present = profile.rows - profile.nulls;
    let tiles = row![
        tile("ROWS", count(profile.rows), ui::TEXT),
        tile("DISTINCT", count(profile.distinct), ui::ACCENT),
        tile(
            "NULL",
            percent(profile.nulls, profile.rows),
            if profile.nulls > 0 { NULL_COLOR } else { ui::TEXT }
        ),
    ]
    .spacing(8);

    let completeness = column![
        row![
            text("Completeness").size(12).color(ui::SOFT).width(Fill),
            text(format!(
                "{} filled  ·  {} NULL",
                count(present),
                count(profile.nulls)
            ))
            .size(12)
            .color(ui::MUTED),
        ],
        split_bar(present, profile.nulls),
    ]
    .spacing(6);

    let mut body = Column::new()
        .spacing(16)
        .push(header)
        .push(tiles)
        .push(completeness);

    if !profile.top.is_empty() {
        let peak = profile.top.first().map_or(1, |(_, n)| *n).max(1);
        let mut bars = Column::new().spacing(10);
        for (value, n) in &profile.top {
            bars = bars.push(
                column![
                    row![
                        text(value)
                            .size(13)
                            .font(Font::MONOSPACE)
                            .color(ui::TEXT)
                            .wrapping(Wrapping::None)
                            .width(Fill),
                        text(count(*n)).size(12).color(ui::SOFT),
                        text(percent(*n, profile.rows))
                            .size(12)
                            .color(ui::MUTED)
                            .width(44)
                            .align_x(iced::Right),
                    ]
                    .spacing(8)
                    .align_y(Center),
                    bar(*n, peak),
                ]
                .spacing(5),
            );
        }
        let title = if profile.distinct > profile.top.len() {
            format!("TOP {} OF {} VALUES", profile.top.len(), count(profile.distinct))
        } else {
            "VALUES".to_owned()
        };
        body = body.push(section_owned(title, bars.into()));
    }

    let stats: Vec<(&str, String)> = match &profile.summary {
        Summary::Numeric { min, max, mean } => vec![
            ("Minimum", min.clone()),
            ("Maximum", max.clone()),
            ("Mean", decimal(*mean)),
        ],
        Summary::Text {
            min,
            max,
            mean_length,
        } => vec![
            ("Minimum", preview(min)),
            ("Maximum", preview(max)),
            ("Mean length", format!("{} chars", decimal(*mean_length))),
        ],
        Summary::None => Vec::new(),
    };
    let mut stats: Vec<(&str, String)> = stats;
    if profile.empty > 0 {
        stats.push((
            "Empty strings",
            format!(
                "{}  ·  {}",
                count(profile.empty),
                percent(profile.empty, profile.rows)
            ),
        ));
    }
    if !stats.is_empty() {
        let mut list = Column::new().spacing(0);
        for (index, (name, value)) in stats.into_iter().enumerate() {
            if index > 0 {
                list = list.push(ui::divider());
            }
            list = list.push(
                row![
                    text(name).size(12).color(ui::MUTED).width(FillPortion(2)),
                    text(value)
                        .size(13)
                        .font(Font::MONOSPACE)
                        .color(ui::TEXT)
                        .wrapping(Wrapping::WordOrGlyph)
                        .width(FillPortion(3)),
                ]
                .spacing(8)
                .padding([8, 12])
                .align_y(Center),
            );
        }
        body = body.push(section(
            "STATISTICS",
            container(list)
                .style(ui::frame(ui::BASE, ui::LINE))
                .width(Fill)
                .into(),
        ));
    }

    let scope = match (profile.filtered, profile.partial) {
        (false, false) => format!("Based on all {} rows.", count(profile.rows)),
        (true, false) => format!("Based on the {} rows that match the filter.", count(profile.rows)),
        (false, true) => format!(
            "Based on the first {} rows loaded. Load more rows to include the rest.",
            count(profile.rows)
        ),
        (true, true) => format!(
            "Based on {} loaded rows that match the filter. Load more rows to include the rest.",
            count(profile.rows)
        ),
    };
    body = body.push(
        row![
            Icon::Inspect.draw(13.0, ui::MUTED),
            text(scope).size(12).color(ui::MUTED).width(Fill),
        ]
        .spacing(6)
        .align_y(Center),
    );
    body.into()
}

fn preview(value: &str) -> String {
    if value.is_empty() {
        "Empty string".into()
    } else {
        Value::Text(value.to_owned()).preview(80).into_owned()
    }
}

fn tile(label: &'static str, value: String, color: Color) -> Element<'static, Message> {
    container(
        column![
            text(label).size(11).font(ui::BOLD).color(ui::MUTED),
            text(value).size(20).font(ui::BOLD).color(color),
        ]
        .spacing(4),
    )
    .padding([10, 12])
    .width(Fill)
    .style(ui::frame(ui::RAISED, ui::LINE))
    .into()
}

fn section<'a>(label: &'static str, content: Element<'a, Message>) -> Element<'a, Message> {
    section_owned(label.to_owned(), content)
}

fn section_owned<'a>(label: String, content: Element<'a, Message>) -> Element<'a, Message> {
    column![text(label).size(11).font(ui::BOLD).color(ui::MUTED), content]
        .spacing(8)
        .into()
}

/// Filled and NULL shares of the analyzed rows as one rounded bar.
fn split_bar(filled: usize, nulls: usize) -> Element<'static, Message> {
    let mut parts = row![].height(8).width(Fill);
    for (n, color) in [(filled, ui::ACCENT), (nulls, NULL_COLOR)] {
        if n > 0 {
            parts = parts.push(fill(color, portion(n, filled + nulls)));
        }
    }
    if filled + nulls == 0 {
        parts = parts.push(fill(ui::RAISED, 1));
    }
    container(parts)
        .style(ui::frame(ui::RAISED, ui::RAISED))
        .clip(true)
        .into()
}

/// One frequency bar, scaled to the most frequent value.
fn bar(n: usize, peak: usize) -> Element<'static, Message> {
    let filled = portion(n, peak);
    let mut parts = row![fill(ui::ACCENT, filled)].height(6).width(Fill);
    if filled < 1000 {
        parts = parts.push(space().width(FillPortion(1000 - filled)));
    }
    container(parts)
        .style(ui::frame(ui::RAISED, ui::RAISED))
        .clip(true)
        .into()
}

/// `n / total` in thousandths, at least 1 so a small share stays visible.
fn portion(n: usize, total: usize) -> u16 {
    ((n as f64 / total.max(1) as f64) * 1000.0)
        .round()
        .clamp(1.0, 1000.0) as u16
}

fn fill(color: Color, portion: u16) -> Element<'static, Message> {
    container(space())
        .width(FillPortion(portion))
        .height(Fill)
        .style(move |_| container::Style {
            background: Some(color.into()),
            border: iced::Border {
                radius: 3.0.into(),
                ..iced::Border::default()
            },
            ..container::Style::default()
        })
        .into()
}

#[cfg(test)]
mod tests;
