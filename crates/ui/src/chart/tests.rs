use super::*;
use castordb_core::browse::{Browse, Sort};
use castordb_core::{ColumnMeta, Page, Row};
use iced::Point;

fn grid(rows: Vec<Row>, done: bool) -> ResultGrid {
    let mut grid = ResultGrid::default();
    grid.append(Page {
        columns: ["category", "units"]
            .map(|s| ColumnMeta {
                name: s.into(),
                type_name: String::new(),
            })
            .into(),
        rows,
        done,
        rows_affected: None,
        ..castordb_core::Page::default()
    });
    grid
}

fn item(label: &str, y: i64) -> Row {
    vec![Value::Text(label.into()), Value::Int(y)]
}

#[test]
fn respects_filter_sort_and_numeric_text() {
    let mut grid = grid(
        vec![
            item("keep A", 3),
            item("omit", 100),
            item("keep B", 9),
            vec![Value::Text("keep C".into()), Value::Text(" 1.25 ".into())],
        ],
        true,
    );
    let _ = grid.apply_local(&Browse {
        search: "keep".into(),
        sort: Some(Sort {
            column: 0,
            descending: true,
        }),
        ..Browse::default()
    });
    let chart = Chart::new(&grid).unwrap();
    assert_eq!(
        chart.data.iter().map(|d| d.y).collect::<Vec<_>>(),
        [1.25, 9.0, 3.0]
    );
    assert_eq!(grid.row_count(), 4);
}

#[test]
fn scatter_needs_two_finite_numbers_and_supports_row_numbers() {
    let grid = grid(
        vec![
            item("name", 4),
            item("3", -2),
            vec![Value::Null, Value::Null],
            vec![Value::Int(1), Value::Float(f64::INFINITY)],
        ],
        true,
    );
    let mut chart = Chart::new(&grid).unwrap();
    let _ = chart.update(Action::Kind(Kind::Scatter), &grid);
    assert_eq!(chart.data.len(), 1);
    assert_eq!(chart.data[0].x, 3.0);
    assert_eq!(chart.data[0].y, -2.0);
    let _ = chart.update(Action::X(0), &grid);
    assert_eq!(chart.data.len(), 2);
    assert!(chart.note.contains("2 skipped"));
    assert_eq!(number(&Value::Text("NaN".into())), None);
}

#[test]
fn pie_rejects_missing_or_partial_totals_even_if_export_consumed_cursor() {
    for values in [
        vec![item("x", 0)],
        vec![item("x", 10), item("y", -1)],
        vec![item("x", 1), vec![Value::Null, Value::Null]],
        vec![item("x", 1); 13],
    ] {
        let grid = grid(values, true);
        let mut chart = Chart::new(&grid).unwrap();
        let _ = chart.update(Action::Kind(Kind::Pie), &grid);
        assert!(chart.error.is_some());
    }
    let mut grid = grid(vec![item("x", 1)], false);
    grid.mark_complete();
    let mut chart = Chart::new(&grid).unwrap();
    let _ = chart.update(Action::Kind(Kind::Pie), &grid);
    assert!(chart.error.is_some());
}

#[test]
fn pie_handles_full_circle_and_hover() {
    let grid = grid(vec![item("only", 42)], true);
    let mut chart = Chart::new(&grid).unwrap();
    let _ = chart.update(Action::Kind(Kind::Pie), &grid);
    let (svg, hits) = chart.draw(800.0, 400.0, None);
    assert!(svg.contains("100.0%") && svg.contains("<circle"));
    assert!(hits[0].contains(Point::new(240.0, 200.0)));
    assert!(!hits[0].contains(Point::ORIGIN));
}

#[test]
fn charts_limit_large_grids_and_label_the_sample() {
    let grid = grid(vec![item("x", 1); 1001], true);
    let mut chart = Chart::new(&grid).unwrap();
    assert_eq!(chart.data.len(), 50);
    assert!(chart.note.contains("first 50 only"));
    let _ = chart.update(Action::Kind(Kind::Line), &grid);
    assert_eq!(chart.data.len(), 1000);
    assert!(chart.note.contains("first 1000 only"));
}

#[test]
fn labels_are_escaped_ticks_are_stable_and_png_has_expected_size() {
    let grid = grid(vec![item("A<&>\0", 8455), item("B", 8000)], true);
    let chart = Chart::new(&grid).unwrap();
    let (svg, _) = chart.draw(1440.0, 810.0, None);
    assert!(svg.contains("A&lt;&amp;&gt;") && svg.contains(">6764</text>"));
    let bytes = drawing::png(&svg).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(&bytes[16..20], &1440u32.to_be_bytes());
    assert_eq!(&bytes[20..24], &810u32.to_be_bytes());
}

#[test]
fn extremes_and_constant_ranges_use_finite_coordinates() {
    for pair in [[f64::MAX, -f64::MAX], [0.0, 0.0], [-8.0, -8.0]] {
        let grid = grid(
            pair.into_iter()
                .map(|v| vec![Value::Float(v), Value::Float(v)])
                .collect(),
            true,
        );
        let mut chart = Chart::new(&grid).unwrap();
        for kind in [Kind::Bars, Kind::Line, Kind::Scatter] {
            let _ = chart.update(Action::Kind(kind), &grid);
            let (svg, _) = chart.draw(600.0, 400.0, None);
            assert!(!svg.contains("NaN") && !svg.contains("inf"));
        }
    }
}
