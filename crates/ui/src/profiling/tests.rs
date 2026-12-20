use super::*;

fn meta(name: &str, type_name: &str) -> ColumnMeta {
    ColumnMeta {
        name: name.into(),
        type_name: type_name.into(),
    }
}

/// One-column rows.
fn rows(values: Vec<Value>) -> Vec<castordb_core::Row> {
    values.into_iter().map(|value| vec![value]).collect()
}

fn profile(values: Vec<Value>) -> Profile {
    Profile::new(0, &meta("c", "TEXT"), &rows(values), false, false)
}

#[test]
fn numbers_with_nulls_report_counts_range_mean_and_frequencies() {
    let p = Profile::new(
        1,
        &meta("price", "REAL"),
        &vec![
            vec![Value::Int(1), Value::Float(9.5)],
            vec![Value::Int(2), Value::Int(3)],
            vec![Value::Int(3), Value::Null],
            vec![Value::Int(4), Value::Float(9.5)],
            vec![Value::Int(5), Value::Float(-2.0)],
        ],
        true,
        false,
    );
    assert_eq!(
        (p.column, p.name.as_str(), p.type_name.as_str()),
        (1, "price", "real")
    );
    assert_eq!((p.rows, p.nulls, p.distinct, p.empty), (5, 1, 3, 0));
    assert_eq!(
        p.summary,
        Summary::Numeric {
            min: "-2".into(),
            max: "9.5".into(),
            mean: 5.0,
        }
    );
    assert_eq!(p.top, vec![("9.5".into(), 2), ("-2".into(), 1), ("3".into(), 1)]);
    assert!(p.partial && !p.filtered);
}

#[test]
fn numeric_text_keeps_its_original_digits() {
    // PostgreSQL `numeric` arrives as text; min and max must not be rounded.
    let p = profile(vec![
        Value::Text("12.50".into()),
        Value::Text(" 3.10 ".into()),
        Value::Text("100.000000000000000001".into()),
    ]);
    let Summary::Numeric { min, max, mean } = p.summary else {
        panic!("expected numeric summary, got {:?}", p.summary);
    };
    assert_eq!((min.as_str(), max.as_str()), (" 3.10 ", "100.000000000000000001"));
    assert!((mean - 115.6 / 3.0).abs() < 1e-9);
}

#[test]
fn text_reports_byte_order_range_mean_length_and_empty_strings() {
    let p = profile(vec![
        Value::Text("Núria".into()),
        Value::Text("anna".into()),
        Value::Text(String::new()),
        Value::Text("Pau".into()),
        Value::Text("Pau".into()),
        Value::Null,
    ]);
    assert_eq!((p.rows, p.nulls, p.distinct, p.empty), (6, 1, 4, 1));
    assert_eq!(
        p.summary,
        Summary::Text {
            min: String::new(),
            max: "anna".into(),
            // 5 + 4 + 0 + 3 + 3 characters, not bytes, over 5 values.
            mean_length: 3.0,
        }
    );
    assert_eq!(p.top[0], ("Pau".into(), 2));
    assert!(p.top.contains(&("Empty string".into(), 1)));
}

#[test]
fn mixed_types_skip_the_summary_but_still_count_values() {
    let p = profile(vec![
        Value::Bool(true),
        Value::Bool(true),
        Value::Int(1),
        Value::Bytes(vec![0xff]),
    ]);
    assert_eq!(p.summary, Summary::None);
    assert_eq!((p.distinct, p.top[0].clone()), (3, ("true".into(), 2)));
    // A number among words is text, not a numeric column.
    let p = profile(vec![Value::Text("7".into()), Value::Text("seven".into())]);
    assert!(matches!(p.summary, Summary::Text { .. }));
}

#[test]
fn top_values_are_capped_and_ties_are_ordered_by_value() {
    let values = (0..20).map(|i| Value::Int(i % 10)).collect();
    let p = profile(values);
    assert_eq!(p.distinct, 10);
    assert_eq!(p.top.len(), TOP_VALUES);
    let labels: Vec<_> = p.top.iter().map(|(v, n)| (v.as_str(), *n)).collect();
    assert_eq!(&labels[..3], &[("0", 2), ("1", 2), ("2", 2)]);
}

#[test]
fn zero_signs_and_nans_are_one_value_each() {
    let p = profile(vec![
        Value::Float(0.0),
        Value::Float(-0.0),
        Value::Float(f64::NAN),
        Value::Float(-f64::NAN),
    ]);
    assert_eq!(p.distinct, 2);
    // NaN is not a usable number, so there is no numeric summary.
    assert_eq!(p.summary, Summary::None);
}

#[test]
fn empty_and_all_null_columns_have_no_summary() {
    let p = profile(Vec::new());
    assert_eq!((p.rows, p.distinct, p.summary.clone()), (0, 0, Summary::None));
    let p = profile(vec![Value::Null, Value::Null]);
    assert_eq!((p.rows, p.nulls, p.distinct), (2, 2, 0));
    assert_eq!(p.summary, Summary::None);
    assert!(p.top.is_empty());
}

#[test]
fn counts_and_percentages_read_well() {
    assert_eq!(count(0), "0");
    assert_eq!(count(999), "999");
    assert_eq!(count(1000), "1,000");
    assert_eq!(count(810_500), "810,500");
    assert_eq!(count(1_234_567), "1,234,567");
    assert_eq!(percent(0, 10), "0%");
    assert_eq!(percent(1, 0), "0%");
    assert_eq!(percent(10, 10), "100%");
    assert_eq!(percent(1, 4), "25%");
    assert_eq!(percent(9_999, 10_000), "99%");
    assert_eq!(percent(1, 30), "3.3%");
    assert_eq!(percent(1, 1000), "0.1%");
    assert_eq!(percent(1, 100_000), "<0.1%");
    assert_eq!(decimal(5.0), "5");
    assert_eq!(decimal(12.346), "12.35");
    assert_eq!(decimal(-0.001), "0");
}
