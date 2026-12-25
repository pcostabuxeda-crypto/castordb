//! Per-tab filter controls and the local view for arbitrary SQL results.

use std::cmp::Ordering;
use std::sync::Arc;

use castordb_core::browse::{Browse, Operator};
use castordb_core::{ColumnMeta, Row, Value};
use iced::widget::{button, column, container, pick_list, row, space, text, text_input};
use iced::{Center, Element, Fill};

use crate::app::Message;
use crate::design::{self as ui, Icon};

#[derive(Debug, Clone)]
pub enum Action {
    Open,
    Close,
    Search(String),
    Column(Option<usize>),
    Compare(Operator),
    Value(String),
    Sort(usize),
    Apply,
    Clear,
}

#[derive(Default)]
pub struct Filters {
    pub open: bool,
    pub draft: Browse,
    pub active: Browse,
    // Preserve the controls if a full-table query fails, e.g. invalid numeric input.
    pub columns: Arc<[ColumnMeta]>,
}

#[derive(Clone, PartialEq)]
struct Choice(Option<usize>, String);

impl std::fmt::Display for Choice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}

impl Filters {
    pub fn view(&self, full: bool) -> Element<'_, Message> {
        use Operator::*;
        const OPS: [Operator; 9] = [
            Contains, Equal, Different, Less, AtMost, Greater, AtLeast, IsNull, NotNull,
        ];
        let choices = std::iter::once(Choice(None, "Any column".into()))
            .chain(
                self.columns
                    .iter()
                    .enumerate()
                    .map(|(i, c)| Choice(Some(i), c.name.clone())),
            )
            .collect::<Vec<_>>();
        let current = choices.iter().find(|c| c.0 == self.draft.column).cloned();
        let search = text_input("Search all columns", &self.draft.search)
            .id("result-search")
            .size(13)
            .padding(6)
            .style(ui::input)
            .on_input(|s| Message::Filter(Action::Search(s)))
            .on_submit(Message::Filter(Action::Apply));
        let scope = if full { "Full table" } else { "Loaded rows" };
        let top = row![
            Icon::Search.draw(15.0, ui::SOFT),
            search,
            text(scope).size(12).color(ui::SOFT),
            ui::tool(Icon::Close, "Hide filters", Message::Filter(Action::Close))
        ]
        .spacing(9)
        .align_y(Center);
        let mut fields = row![
            pick_list(choices, current, |c| Message::Filter(Action::Column(c.0)))
                .width(132)
                .text_size(13)
                .padding(6)
        ]
        .align_y(Center)
        .spacing(6);
        if self.draft.column.is_some() {
            fields = fields.push(
                pick_list(OPS, Some(self.draft.operator), |op| {
                    Message::Filter(Action::Compare(op))
                })
                .text_size(12)
                .padding(6)
                .width(118),
            );
            if self.draft.operator.needs_value() {
                fields = fields.push(
                    text_input("Value", &self.draft.value)
                        .size(13)
                        .padding(6)
                        .style(ui::input)
                        .on_input(|s| Message::Filter(Action::Value(s)))
                        .on_submit(Message::Filter(Action::Apply)),
                );
            } else {
                fields = fields.push(space().width(Fill));
            }
        } else {
            fields = fields.push(space().width(Fill));
        }
        let fields = fields
            .push(
                button(text("Clear").size(13))
                    .style(ui::quiet)
                    .padding([6, 9])
                    .on_press(Message::Filter(Action::Clear)),
            )
            .push(
                button(text("Apply").size(13).font(ui::BOLD))
                    .style(ui::primary)
                    .padding([6, 12])
                    .on_press(Message::Filter(Action::Apply)),
            );
        let mut layout = column![top].spacing(7);
        if !self.draft.key.is_empty() {
            let key: Vec<_> = self
                .draft
                .key
                .iter()
                .map(|(column, value)| format!("{column} = {}", value.preview(40)))
                .collect();
            layout = layout.push(
                row![
                    Icon::Key.draw(15.0, ui::SOFT),
                    text("Referenced row").size(12).color(ui::SOFT),
                    text(key.join(" AND "))
                        .size(13)
                        .wrapping(iced::widget::text::Wrapping::None),
                ]
                .spacing(9)
                .align_y(Center),
            );
        }
        container(layout.push(fields))
            .padding([9, 14])
            .clip(true)
            .style(ui::surface(ui::PANEL))
            .into()
    }
}

// Index the original rows so copying and export keep their source identities.
pub fn project(rows: &[Row], view: &Browse) -> Vec<usize> {
    let needle = view.search.to_lowercase();
    let value = view.value.to_lowercase();
    let mut indices = (0..rows.len())
        .filter(|&i| {
            let row = &rows[i];
            view.column
                .is_none_or(|c| row.get(c).is_some_and(|v| matches_filter(v, view, &value)))
                && (needle.is_empty() || row.iter().any(|v| v.to_text().to_lowercase().contains(&needle)))
        })
        .collect::<Vec<_>>();
    if let Some(sort) = view.sort {
        indices.sort_by(|&a, &b| {
            let at = |i: usize| rows[i].get(sort.column).unwrap_or(&Value::Null);
            let order = compare(at(a), at(b));
            if sort.descending {
                order.reverse()
            } else {
                order
            }
        });
    }
    indices
}

fn matches_filter(cell: &Value, view: &Browse, lower: &str) -> bool {
    use Operator::*;
    match view.operator {
        IsNull => return cell.is_null(),
        NotNull => return !cell.is_null(),
        _ if cell.is_null() => return false,
        Contains => return cell.to_text().to_lowercase().contains(lower),
        _ => {}
    }
    let input = view.value.as_str();
    let order = match cell {
        Value::Int(n) => input
            .parse::<i64>()
            .ok()
            .map(|m| n.cmp(&m))
            .or_else(|| input.parse::<f64>().ok().map(|m| compare_number(*n, m))),
        Value::Float(n) => input.parse::<f64>().ok().and_then(|m| n.partial_cmp(&m)),
        _ => Some(cell.to_text().as_ref().cmp(input)),
    };
    match order {
        Some(cmp) => match view.operator {
            Equal => cmp.is_eq(),
            Different => cmp.is_ne(),
            Less => cmp.is_lt(),
            AtMost => cmp.is_le(),
            Greater => cmp.is_gt(),
            AtLeast => cmp.is_ge(),
            _ => false,
        },
        None => view.operator == Different,
    }
}

// A direct cast to f64 can make two distinct large integers compare equal
// to the same float, violating the sort's total ordering.
fn compare_number(integer: i64, float: f64) -> Ordering {
    (integer as f64)
        .total_cmp(&float)
        .then_with(|| (integer as i128).cmp(&(float as i128)))
}

fn compare(a: &Value, b: &Value) -> Ordering {
    use Value::*;
    let rank = |v: &Value| match v {
        Null => 0,
        Bool(_) => 1,
        Int(_) | Float(_) => 2,
        Text(_) => 3,
        Bytes(_) => 4,
    };
    match (a, b) {
        (Int(a), Int(b)) => a.cmp(b),
        (Float(a), Float(b)) => a.total_cmp(b),
        (Int(a), Float(b)) => compare_number(*a, *b),
        (Float(a), Int(b)) => compare_number(*b, *a).reverse(),
        (Bool(a), Bool(b)) => a.cmp(b),
        (Text(a), Text(b)) => a.cmp(b),
        (Bytes(a), Bytes(b)) => a.cmp(b),
        _ => rank(a).cmp(&rank(b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_numeric_rows_keep_precision_and_nulls_are_explicit() {
        let rows = vec![
            vec![Value::Int(9_007_199_254_740_993)],
            vec![Value::Null],
            vec![Value::Float(9_007_199_254_740_992.0)],
            vec![Value::Int(2)],
        ];
        let mut view = Browse::default();
        view.cycle_sort(0);
        assert_eq!(project(&rows, &view), [1, 3, 2, 0]);
        view.column = Some(0);
        view.operator = Operator::Less;
        view.value = "2.5".into();
        assert_eq!(project(&rows, &view), [3]);
        view.operator = Operator::IsNull;
        assert_eq!(project(&rows, &view), [1]);
    }

    #[test]
    fn different_operator_keeps_numeric_rows_on_non_numeric_input() {
        let rows = [vec![Value::Int(10)], vec![Value::Float(2.5)], vec![Value::Null]];
        let mut view = Browse {
            column: Some(0),
            operator: Operator::Different,
            value: "abc".into(),
            ..Browse::default()
        };
        // Both non-null numeric rows differ from non-numeric input; NULL stays excluded.
        assert_eq!(project(&rows, &view), [0, 1]);

        view.operator = Operator::Equal;
        assert!(project(&rows, &view).is_empty());
    }
}
