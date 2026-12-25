//! Selection summaries use display coordinates, just like copying a range.
//! Only the selected cells are visited, and only when the selection changes.

use super::{GridAction, ResultGrid, Selection};
use crate::app::Message;
use crate::design::{self as ui, Icon};
use castordb_core::{ColumnMeta, Value};
use iced::widget::{container, row, text};
use iced::{Center, Element, Fill, Font, Task};
use std::future::Future;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

#[cfg(test)]
mod tests;

const INLINE_CELLS: usize = 4096;
type Metrics = Vec<(&'static str, String)>;

#[derive(Debug)]
pub(super) struct SelectionStats {
    pub cells: usize,
    // Each selection owns a fresh slot. A late worker can never replace the
    // summary for a different range, query or tab.
    metrics: Arc<OnceLock<Metrics>>,
}

impl SelectionStats {
    fn new(cells: usize) -> Self {
        Self {
            cells,
            metrics: Arc::default(),
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let mut bar = row![
            row![Icon::Function.draw(15.0, ui::ACCENT), ui::heading("SELECTION")]
                .align_y(Center)
                .spacing(6)
        ]
        .spacing(18)
        .align_y(Center);
        if let Some(metrics) = self.metrics.get() {
            for (name, value) in metrics {
                let color = if *name == "Sum" { ui::ACCENT } else { ui::TEXT };
                bar = bar.push(
                    row![
                        text(*name).size(12).color(ui::SOFT),
                        text(value.as_str()).font(Font::MONOSPACE).size(13).color(color)
                    ]
                    .align_y(Center)
                    .spacing(6),
                );
            }
        } else {
            bar = bar.push(text("Calculating…").size(12).color(ui::SOFT));
        }
        container(bar.wrap().vertical_spacing(5))
            .padding([7, 14])
            .width(Fill)
            .style(ui::surface(ui::PANEL))
            .into()
    }
}

struct Run {
    column: usize,
    positions: Range<usize>,
}

impl ResultGrid {
    /// A plain row selection survives a layout change. A single cell needs no bar.
    pub(super) fn refresh_single_stats(&mut self) {
        self.stats = None;
        let Some(Selection::Row(index)) = self.selected else {
            return;
        };
        let Some(row) = self.rows.get(index) else { return };
        let display = self.layout.display();
        if display.len() > 1 {
            let mut summary = Summary::default();
            for &column in display {
                summary.add(row.get(column), &self.columns[column]);
            }
            let stats = SelectionStats::new(display.len());
            let _ = stats.metrics.set(summary.metrics());
            self.stats = Some(stats);
        }
    }

    /// Sort rectangles by top edge. In each column only the portion below
    /// the previous end is new. No bitmap or bounding rectangle is needed.
    fn runs(&self) -> Vec<Run> {
        let mut blocks = self.blocks.clone();
        blocks.sort_unstable_by_key(|b| b.top);
        let display = self.layout.display();
        let mut ends = vec![0; display.len()];
        let mut runs = Vec::new();
        for block in blocks {
            let end = (block.bottom + 1).min(self.visible_count());
            for at in block.left..(block.right + 1).min(display.len()) {
                let start = block.top.max(ends[at]);
                if start < end {
                    runs.push(Run {
                        column: display[at],
                        positions: start..end,
                    });
                    ends[at] = end;
                }
            }
        }
        runs
    }

    pub(super) fn refresh_range_stats(&mut self) -> Task<Message> {
        match self.prepare_stats() {
            Some(work) => Task::perform(work, |()| GridAction::StatsReady.into()),
            None => Task::none(),
        }
    }

    /// Small ranges finish inline. A larger selection shares the existing
    /// row buffers and sort order with a cancellable background calculation.
    fn prepare_stats(&mut self) -> Option<impl Future<Output = ()> + Send + 'static> {
        let runs = self.runs();
        let cells = runs.iter().map(|run| run.positions.len()).sum();
        self.stats = None;
        if cells < 2 {
            return None;
        }
        let stats = SelectionStats::new(cells);
        let slot = Arc::downgrade(&stats.metrics);
        self.stats = Some(stats);
        let rows = Arc::clone(&self.rows);
        let columns = Arc::clone(&self.columns);
        let order = self.local.as_ref().map(|(_, indices)| Arc::clone(indices));
        let active = slot.clone();
        let calculate = move || {
            let mut summary = Summary::default();
            for run in runs {
                for position in run.positions {
                    if position % 1024 == 0 && active.strong_count() == 0 {
                        return;
                    }
                    let source = order.as_ref().map_or(position, |indices| indices[position]);
                    summary.add(rows[source].get(run.column), &columns[run.column]);
                }
            }
            if let Some(current) = active.upgrade() {
                let _ = current.set(summary.metrics());
            }
        };
        if cells <= INLINE_CELLS {
            calculate();
            None
        } else {
            Some(async move {
                if tokio::task::spawn_blocking(calculate).await.is_err() {
                    if let Some(current) = slot.upgrade() {
                        let _ = current.set(vec![("Summary", "Unavailable".into())]);
                    }
                }
            })
        }
    }
}

#[derive(Default)]
struct Summary {
    count: usize,
    nulls: usize,
    numbers: usize,
    integers: i128,
    min_int: i64,
    max_int: i64,
    floats: bool,
    sum: f64,
    correction: f64,
    min: f64,
    max: f64,
}

// Drivers preserve DECIMAL and some wide numbers as text. Never parse codes,
// telephone numbers or other numeric-looking strings in ordinary text fields.
fn numeric_text(meta: &ColumnMeta) -> bool {
    let kind = meta.type_name.split(['(', ' ']).next().unwrap_or_default();
    [
        "numeric", "decimal", "money", "bigint", "ubigint", "hugeint", "uhugeint",
    ]
    .iter()
    .any(|name| kind.eq_ignore_ascii_case(name))
}

impl Summary {
    fn add(&mut self, value: Option<&Value>, meta: &ColumnMeta) {
        let Some(value) = value.filter(|v| !v.is_null()) else {
            self.nulls += 1;
            return;
        };
        self.count += 1;
        let n = match value {
            Value::Int(i) => {
                self.integers += i128::from(*i);
                self.min_int = if self.numbers == 0 {
                    *i
                } else {
                    self.min_int.min(*i)
                };
                self.max_int = if self.numbers == 0 {
                    *i
                } else {
                    self.max_int.max(*i)
                };
                *i as f64
            }
            Value::Float(f) if f.is_finite() => *f,
            Value::Text(s) if s.len() <= 128 && numeric_text(meta) => {
                let Some(f) = s.trim().parse::<f64>().ok().filter(|v| v.is_finite()) else {
                    return;
                };
                f
            }
            _ => return,
        };
        self.floats |= !matches!(value, Value::Int(_));
        self.min = if self.numbers == 0 { n } else { self.min.min(n) };
        self.max = if self.numbers == 0 { n } else { self.max.max(n) };
        self.numbers += 1;
        // Neumaier summation keeps small amounts when large values cancel.
        let total = self.sum + n;
        self.correction += if self.sum.abs() >= n.abs() {
            (self.sum - total) + n
        } else {
            (n - total) + self.sum
        };
        self.sum = total;
    }

    fn metrics(self) -> Metrics {
        let mut metrics = vec![
            ("Count", self.count.to_string()),
            ("NULL", self.nulls.to_string()),
        ];
        if self.numbers == 0 {
            return metrics;
        }
        if self.numbers != self.count {
            metrics.push(("Numbers", self.numbers.to_string()));
        }
        let (sum, avg, min, max) = if self.floats {
            let total = self.sum + self.correction;
            (
                decimal(total),
                decimal(total / self.numbers as f64),
                decimal(self.min),
                decimal(self.max),
            )
        } else {
            (
                self.integers.to_string(),
                integer_mean(self.integers, self.numbers),
                self.min_int.to_string(),
                self.max_int.to_string(),
            )
        };
        metrics.extend([("Sum", sum), ("Average", avg), ("Min", min), ("Max", max)]);
        metrics
    }
}

fn decimal(n: f64) -> String {
    if !n.is_finite() {
        return "Overflow".into();
    }
    if n == 0.0 {
        return "0".into();
    }
    if !(0.000001..1e15).contains(&n.abs()) {
        return format!("{n:.6e}");
    }
    format!("{n:.6}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .into()
}

// Keep the integer part exact even above the precision of f64.
fn integer_mean(sum: i128, count: usize) -> String {
    let n = count as u128;
    let magnitude = sum.unsigned_abs();
    let fraction = ((magnitude % n) * 1_000_000 + n / 2) / n;
    let whole = magnitude / n + fraction / 1_000_000;
    if whole == 0 && fraction == 0 && sum != 0 {
        return decimal(sum as f64 / count as f64);
    }
    let sign = if sum < 0 { "-" } else { "" };
    format!("{sign}{whole}.{:06}", fraction % 1_000_000)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .into()
}
