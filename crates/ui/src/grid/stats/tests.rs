use super::*;
use crate::grid::Selection;
use castordb_core::browse::{Browse, Sort};
use castordb_core::{Page, Row, Value::*};
use iced::keyboard::Modifiers;

fn grid(types: &[&str], rows: Vec<Row>) -> ResultGrid {
    let mut grid = ResultGrid::default();
    grid.append(Page {
        columns: types
            .iter()
            .enumerate()
            .map(|(i, ty)| ColumnMeta {
                name: format!("c{i}"),
                type_name: ty.to_string(),
            })
            .collect(),
        rows,
        done: true,
        rows_affected: None,
        ..castordb_core::Page::default()
    });
    grid
}

fn click(g: &mut ResultGrid, modifiers: Modifiers, row: usize, column: Option<usize>) {
    let _ = g.apply(GridAction::Pressed(modifiers));
    let _ = g.apply(GridAction::Click {
        position: row,
        column,
    });
}

fn metric<'a>(g: &'a ResultGrid, label: &str) -> Option<&'a str> {
    g.stats
        .as_ref()?
        .metrics
        .get()?
        .iter()
        .find(|(name, _)| *name == label)
        .map(|(_, value)| value.as_str())
}

#[test]
fn mixed_values_use_only_finite_numbers_for_arithmetic() {
    let mut g = grid(
        &[
            "int",
            "real",
            "DECIMAL(20,2)",
            "text",
            "text",
            "bool",
            "blob",
            "real",
            "real",
        ],
        vec![vec![
            Int(-4),
            Float(1.25),
            Text("8.75".into()),
            Text("00123".into()),
            Text(String::new()),
            Bool(false),
            Bytes(vec![1]),
            Null,
            Float(f64::NAN),
        ]],
    );
    g.select(Selection::Row(0));
    assert_eq!(metric(&g, "Count"), Some("8"));
    assert_eq!(metric(&g, "NULL"), Some("1"));
    assert_eq!(metric(&g, "Numbers"), Some("3"));
    assert_eq!(metric(&g, "Sum"), Some("6"));
    assert_eq!(metric(&g, "Average"), Some("2"));
    assert_eq!(metric(&g, "Min"), Some("-4"));
    assert_eq!(metric(&g, "Max"), Some("8.75"));
}

#[test]
fn overlap_and_separate_ranges_match_copied_cells_without_counting_gaps() {
    let mut g = grid(
        &["int"; 3],
        vec![
            vec![Int(1), Int(2), Int(3)],
            vec![Int(4), Int(5), Int(6)],
            vec![Int(7), Int(8), Int(9)],
        ],
    );
    click(&mut g, Modifiers::empty(), 2, Some(2));
    assert!(g.stats.is_none());
    click(&mut g, Modifiers::SHIFT, 1, Some(1));
    click(&mut g, Modifiers::COMMAND, 0, Some(0));
    click(&mut g, Modifiers::SHIFT, 1, Some(1));
    assert_eq!(g.selected_cell_count(), 7);
    assert_eq!(g.copy_text(false).unwrap().1, 7);
    assert_eq!(metric(&g, "Sum"), Some("35"));
    assert_eq!(metric(&g, "Average"), Some("5"));
    click(&mut g, Modifiers::COMMAND, 0, Some(0));
    assert_eq!(metric(&g, "Count"), Some("7"));
    click(&mut g, Modifiers::empty(), 0, Some(1));
    assert!(g.stats.is_none());
}

#[test]
fn filtered_sorted_rows_and_pinned_visible_columns_define_the_range() {
    let mut g = grid(
        &["int", "int", "int", "text"],
        vec![
            vec![Int(1), Int(10), Int(100), Text("keep".into())],
            vec![Int(8), Int(80), Int(800), Text("omit".into())],
            vec![Int(3), Int(30), Int(300), Text("keep".into())],
            vec![Int(2), Int(20), Int(200), Text("keep".into())],
        ],
    );
    let _ = g.apply_local(&Browse {
        search: "keep".into(),
        sort: Some(Sort {
            column: 0,
            descending: true,
        }),
        ..Browse::default()
    });
    let _ = g.apply(GridAction::Pin(2, true));
    let _ = g.apply(GridAction::Hide(0));
    click(&mut g, Modifiers::empty(), 0, Some(2));
    click(&mut g, Modifiers::SHIFT, 1, Some(1));
    assert_eq!(metric(&g, "Sum"), Some("550"));
    // A new top row changes the display positions and clears the range.
    g.append(Page {
        columns: g.columns.clone(),
        rows: vec![vec![Int(4), Int(40), Int(400), Text("keep".into())]],
        done: true,
        rows_affected: None,
        ..castordb_core::Page::default()
    });
    assert!(g.stats.is_none());
    click(&mut g, Modifiers::empty(), 1, None);
    assert_eq!(metric(&g, "Sum"), Some("330"));
    let _ = g.apply(GridAction::Hide(1));
    assert_eq!(metric(&g, "Sum"), Some("300"));
    let _ = g.apply_local(&Browse::default());
    assert!(g.stats.is_none());
}

#[test]
fn null_ranges_do_not_fabricate_zero_and_reset_drops_the_summary() {
    let mut g = grid(&["int"], vec![vec![Null], vec![Null]]);
    click(&mut g, Modifiers::empty(), 0, None);
    click(&mut g, Modifiers::SHIFT, 1, None);
    assert_eq!(metric(&g, "Count"), Some("0"));
    assert_eq!(metric(&g, "NULL"), Some("2"));
    assert_eq!(metric(&g, "Sum"), None);
    let _ = g.reset();
    assert!(g.stats.is_none());
}

#[test]
fn integer_sums_and_averages_keep_digits_beyond_float_precision() {
    let mut g = grid(&["int"; 2], vec![vec![Int(i64::MAX), Int(i64::MAX - 1)]]);
    g.select(Selection::Row(0));
    assert_eq!(metric(&g, "Sum"), Some("18446744073709551613"));
    assert_eq!(metric(&g, "Average"), Some("9223372036854775806.5"));
    assert_eq!(metric(&g, "Min"), Some("9223372036854775806"));
    assert_eq!(metric(&g, "Max"), Some("9223372036854775807"));
    assert_eq!(integer_mean(-2, 3), "-0.666667");
    assert_eq!(integer_mean(1, 4_000_000), "2.500000e-7");
}

#[test]
fn floating_sum_preserves_small_terms_and_reports_overflow() {
    let mut g = grid(
        &["real"; 3],
        vec![
            vec![Float(1e20), Float(0.5), Float(-1e20)],
            vec![Float(f64::MAX), Float(f64::MAX), Float(f64::INFINITY)],
        ],
    );
    g.select(Selection::Row(0));
    assert_eq!(metric(&g, "Sum"), Some("0.5"));
    g.select(Selection::Row(1));
    assert_eq!(metric(&g, "Sum"), Some("Overflow"));
}

#[tokio::test]
async fn large_selections_use_a_worker_and_ignore_stale_results() {
    let mut g = grid(&["int"], vec![vec![Int(3)]; INLINE_CELLS + 1]);
    click(&mut g, Modifiers::empty(), 0, Some(0));
    g.modifiers = Modifiers::SHIFT;
    let task = g.click(INLINE_CELLS, Some(0));
    assert!(task.units() > 0);
    assert_eq!(g.selected_cell_count(), INLINE_CELLS + 1);
    assert_eq!(metric(&g, "Count"), None);
    drop(task);
    g.prepare_stats().expect("background work").await;
    assert_eq!(metric(&g, "Sum"), Some("12291"));
    let stale = g.prepare_stats().expect("second calculation");
    click(&mut g, Modifiers::SHIFT, 1, Some(0));
    stale.await;
    assert_eq!(metric(&g, "Sum"), Some("6"));
}
