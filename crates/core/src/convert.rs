//! Column types that every engine has in some form, to take a table and its
//! values from one engine to another.

use std::borrow::Cow;

use crate::types::{base_type, hex};
use crate::{DriverKind, Value};

/// Digits that a decimal has when its column does not say how many.
const DECIMAL: (u32, u32) = (38, 10);
/// Significant digits that SQLite always keeps of a number with decimals.
const SQLITE_DIGITS: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Type {
    Bool,
    /// With its bits: 16, 32 or 64.
    Int(u8),
    /// Total digits and decimals, if the column has a limit.
    Decimal(Option<(u32, u32)>),
    Real,
    Double,
    /// With its most characters, if the column has a limit. Also what the other
    /// engines do not have, such as arrays: the value is their text.
    Text(Option<u32>),
    Json,
    Uuid,
    Bytes,
    Date,
    Time,
    DateTime,
    /// A moment, with its difference from UTC.
    Moment,
}

impl Type {
    pub fn of(kind: DriverKind, data_type: &str) -> Self {
        let name = base_type(data_type.trim()).to_ascii_lowercase();
        let (word, arguments) = match name.split_once('(') {
            Some((word, rest)) => (word.trim(), rest.split(')').next().unwrap_or_default()),
            None => (name.as_str(), ""),
        };
        let numbers: Vec<u32> = arguments
            .split(',')
            .filter_map(|n| n.split_whitespace().next()?.parse().ok())
            .collect();
        let unsigned = name.contains("unsigned") || word.starts_with("uint") || word.starts_with("ubig");
        let word = word.split_whitespace().next().unwrap_or_default();
        if name.contains('[') {
            // `integer[]`
            return Self::Text(None);
        }
        let zoned = name.contains("with time zone") || name.contains("with local time zone");
        let decimal = || match numbers[..] {
            [digits] if digits <= DECIMAL.0 => Self::Decimal(Some((digits, 0))),
            [digits, scale] if digits <= DECIMAL.0 && scale <= digits => Self::Decimal(Some((digits, scale))),
            _ => Self::Decimal(None),
        };
        match (kind, word) {
            (DriverKind::Oracle, "number") => {
                return match (numbers.as_slice(), arguments.starts_with('*')) {
                    ([digits] | [digits, 0], false) => match digits {
                        0..=4 => Self::Int(16),
                        5..=9 => Self::Int(32),
                        10..=18 => Self::Int(64),
                        _ => decimal(),
                    },
                    // `NUMBER(*,0)` is what INTEGER becomes.
                    (_, true) => Self::Decimal(Some((38, 0))),
                    _ => decimal(),
                };
            }
            (DriverKind::Oracle, "date") => return Self::DateTime,
            (DriverKind::Oracle, "long") if name.contains("raw") => return Self::Bytes,
            // Not a date: SQL Server numbers the versions of a row with it.
            (DriverKind::SqlServer, "timestamp" | "rowversion") => return Self::Bytes,
            (DriverKind::SqlServer, "bit") => return Self::Bool,
            (DriverKind::SqlServer, "float") if numbers.first().is_none_or(|bits| *bits > 24) => {
                return Self::Double
            }
            (DriverKind::MySql, "tinyint") if numbers == [1] => return Self::Bool,
            (DriverKind::MySql, "bit") => return Self::Bytes,
            // MySQL keeps it in UTC.
            (DriverKind::MySql, "timestamp") => return Self::Moment,
            // Here the number counts bytes, not bits.
            (DriverKind::ClickHouse, "int8") => return Self::Int(16),
            (DriverKind::ClickHouse, "decimal32") => return sized_decimal(9, &numbers),
            (DriverKind::ClickHouse, "decimal64") => return sized_decimal(18, &numbers),
            (DriverKind::ClickHouse, "decimal128") => return sized_decimal(38, &numbers),
            // It can have more digits than any other number.
            (DriverKind::Oracle, "float") => return Self::Decimal(None),
            (kind, _) if kind.is_sqlite() => return Self::sqlite(&name, word),
            _ => {}
        }
        match word {
            "bool" | "boolean" => Self::Bool,
            "uint64" | "ubigint" => Self::Decimal(Some((20, 0))),
            "bigint" if unsigned => Self::Decimal(Some((20, 0))),
            "tinyint" | "utinyint" | "uint8" | "smallint" | "int2" | "int16" | "smallserial" | "year" => {
                Self::Int(if unsigned && word == "smallint" { 32 } else { 16 })
            }
            "usmallint" | "uint16" | "mediumint" | "integer" | "int" | "int4" | "int32" | "serial" => {
                let wide = unsigned && matches!(word, "int" | "integer");
                Self::Int(if wide { 64 } else { 32 })
            }
            "uinteger" | "uint32" | "bigint" | "int8" | "int64" | "bigserial" => Self::Int(64),
            "hugeint" | "uhugeint" | "int128" | "uint128" | "int256" | "uint256" => Self::Decimal(None),
            "decimal" | "numeric" | "dec" => decimal(),
            // PostgreSQL writes it with its currency.
            "money" if kind != DriverKind::Postgres => Self::Decimal(Some((19, 4))),
            "smallmoney" => Self::Decimal(Some((10, 4))),
            "real" | "float4" | "float32" | "binary_float" => Self::Real,
            "float" if matches!(kind, DriverKind::MySql | DriverKind::DuckDb) => Self::Real,
            "float" | "float8" | "float64" | "double" | "binary_double" => Self::Double,
            "char" | "character" | "varchar" | "varchar2" | "nvarchar" | "nvarchar2" | "nchar" | "bpchar" => {
                Self::Text(numbers.first().copied())
            }
            "json" | "jsonb" => Self::Json,
            "uuid" | "uniqueidentifier" => Self::Uuid,
            "blob" | "bytea" | "binary" | "varbinary" | "image" | "raw" | "tinyblob" | "mediumblob"
            | "longblob" => Self::Bytes,
            "date" | "date32" => Self::Date,
            "time" if !zoned => Self::Time,
            "timestamptz" | "datetimeoffset" => Self::Moment,
            "timestamp" if zoned => Self::Moment,
            "timestamp" | "timestamp_s" | "timestamp_ms" | "timestamp_ns" | "datetime" | "datetime2"
            | "datetime64" | "smalldatetime" => Self::DateTime,
            _ => Self::Text(None),
        }
    }

    /// Lengths are only a hint in SQLite, so do not hold the rows to them.
    fn sqlite(name: &str, word: &str) -> Self {
        match word {
            "boolean" | "bool" => Self::Bool,
            "date" => Self::Date,
            "datetime" | "timestamp" => Self::DateTime,
            "time" => Self::Time,
            "decimal" | "numeric" => Self::Decimal(None),
            "json" => Self::Json,
            "uuid" => Self::Uuid,
            _ if name.contains("int") => Self::Int(64),
            _ if name.contains("blob") => Self::Bytes,
            _ if ["real", "floa", "doub"].iter().any(|part| name.contains(part)) => Self::Double,
            _ => Self::Text(None),
        }
    }

    /// The type for `CREATE TABLE`. Some engines limit the size of a `key`, or
    /// of any other column with an index.
    pub fn sql(self, kind: DriverKind, key: bool) -> Cow<'static, str> {
        use DriverKind::*;
        let name = match self {
            Self::Bool => match kind {
                SqlServer => "BIT",
                Oracle => "NUMBER(1)",
                ClickHouse => "Bool",
                _ => "BOOLEAN",
            },
            Self::Int(bits) => match (kind, bits) {
                (Sqlite | LibSql, _) => "INTEGER",
                (ClickHouse, 16) => "Int16",
                (ClickHouse, 32) => "Int32",
                (ClickHouse, _) => "Int64",
                (Oracle, 16) => "NUMBER(5)",
                (Oracle, 32) => "NUMBER(10)",
                (Oracle, _) => "NUMBER(19)",
                (_, 16) => "SMALLINT",
                (_, 32) => "INTEGER",
                _ => "BIGINT",
            },
            Self::Decimal(size) => {
                let (digits, scale) = match (kind, size) {
                    (Sqlite | LibSql | Postgres, None) => return "NUMERIC".into(),
                    (Oracle, None) => return "NUMBER".into(),
                    _ => size.unwrap_or(DECIMAL),
                };
                let name = match kind {
                    ClickHouse => "Decimal",
                    Oracle => "NUMBER",
                    _ => "DECIMAL",
                };
                return format!("{name}({digits},{scale})").into();
            }
            Self::Real => match kind {
                MySql => "FLOAT",
                ClickHouse => "Float32",
                Oracle => "BINARY_FLOAT",
                _ => "REAL",
            },
            Self::Double => match kind {
                Sqlite | LibSql => "REAL",
                SqlServer => "FLOAT",
                ClickHouse => "Float64",
                Oracle => "BINARY_DOUBLE",
                _ => "DOUBLE PRECISION",
            },
            Self::Text(size) => match (kind, size) {
                (MySql, None) if key => "VARCHAR(255)",
                (MySql, Some(size)) if size <= 1000 => return format!("VARCHAR({size})").into(),
                (MySql, _) => "LONGTEXT",
                (SqlServer, None) if key => "NVARCHAR(450)",
                (SqlServer, Some(size)) if size <= 4000 => return format!("NVARCHAR({size})").into(),
                (SqlServer, _) => "NVARCHAR(MAX)",
                (Oracle, Some(size)) if size <= 4000 => return format!("VARCHAR2({size} CHAR)").into(),
                // Oracle does not compare a CLOB.
                (Oracle, _) if key => "VARCHAR2(4000)",
                (Oracle, _) => "CLOB",
                (Postgres, Some(size)) => return format!("VARCHAR({size})").into(),
                (DuckDb, _) => "VARCHAR",
                (ClickHouse, _) => "String",
                _ => "TEXT",
            },
            Self::Json => match kind {
                Sqlite | LibSql => "TEXT",
                Postgres => "jsonb",
                SqlServer => "NVARCHAR(MAX)",
                ClickHouse => "String",
                Oracle => "CLOB",
                DuckDb | MySql => "JSON",
            },
            Self::Uuid => match kind {
                Sqlite | LibSql => "TEXT",
                MySql => "CHAR(36)",
                SqlServer => "UNIQUEIDENTIFIER",
                Oracle => "VARCHAR2(36)",
                _ => "UUID",
            },
            Self::Bytes => match kind {
                Postgres => "BYTEA",
                MySql if key => "VARBINARY(255)",
                MySql => "LONGBLOB",
                SqlServer if key => "VARBINARY(900)",
                SqlServer => "VARBINARY(MAX)",
                ClickHouse => "String",
                Oracle if key => "RAW(2000)",
                _ => "BLOB",
            },
            Self::Date => match kind {
                ClickHouse => "Date32",
                _ => "DATE",
            },
            Self::Time => match kind {
                MySql => "TIME(6)",
                ClickHouse => "String",
                Oracle => "VARCHAR2(20)",
                _ => "TIME",
            },
            Self::DateTime | Self::Moment => match (kind, self) {
                (Sqlite | LibSql, _) => "DATETIME",
                (MySql, _) => "DATETIME(6)",
                (ClickHouse, Self::Moment) => "DateTime64(6, 'UTC')",
                (ClickHouse, _) => "DateTime64(6)",
                (SqlServer, Self::Moment) => "DATETIMEOFFSET",
                (SqlServer, _) => "DATETIME2",
                (_, Self::Moment) => "TIMESTAMP WITH TIME ZONE",
                _ => "TIMESTAMP",
            },
        };
        name.into()
    }

    /// `value` as a column of this type takes it on `kind`, or why it does not fit.
    pub fn value(self, kind: DriverKind, value: Value) -> Result<Value, String> {
        if value.is_null() {
            return Ok(value);
        }
        let wrong = |value: &Value, what: &str| Err(format!("{:?} is not {what}", value.preview(40)));
        match (self, value) {
            (Self::Bool, value) => match (&value, value.to_text().to_ascii_lowercase().as_str()) {
                (Value::Bool(_), _) => Ok(value),
                (_, "1" | "true" | "t") => Ok(Value::Bool(true)),
                (_, "0" | "false" | "f") => Ok(Value::Bool(false)),
                _ => wrong(&value, "true or false"),
            },
            (Self::Int(_), Value::Bool(flag)) => Ok(Value::Int(flag.into())),
            (Self::Int(_), value @ Value::Int(_)) => Ok(value),
            (Self::Int(_), value) => match value.to_text().parse() {
                Ok(number) => Ok(Value::Int(number)),
                Err(_) => wrong(&value, "a whole number"),
            },
            (Self::Decimal(_) | Self::Real | Self::Double, Value::Bool(flag)) => Ok(Value::Int(flag.into())),
            (Self::Decimal(size), Value::Text(text)) => {
                let whole = text.trim_start_matches(['-', '+', '0', '.']);
                let whole = if text.contains('.') {
                    whole.trim_end_matches('0')
                } else {
                    whole
                };
                let digits = whole.bytes().filter(u8::is_ascii_digit).count();
                if kind.is_sqlite() && digits > SQLITE_DIGITS && text.parse::<i64>().is_err() {
                    return Err(format!("{text} has more digits than a SQLite number keeps"));
                }
                // The engines round without a word.
                let scale = match (kind, size) {
                    (DriverKind::Postgres | DriverKind::Oracle, None) => None,
                    (kind, _) if kind.is_sqlite() => None,
                    _ => Some(size.unwrap_or(DECIMAL).1),
                };
                let decimals = text
                    .split_once('.')
                    .map_or(0, |(_, d)| d.trim_end_matches('0').len());
                match scale {
                    Some(scale) if decimals > scale as usize => {
                        Err(format!("{text} has more than {scale} decimals"))
                    }
                    _ => Ok(Value::Text(text)),
                }
            }
            // One kind of value per column, for the engines that look at a whole batch.
            (Self::Decimal(_), value) => Ok(Value::Text(value.to_text().into_owned())),
            (Self::Real | Self::Double, value) => match value.to_text().parse() {
                Ok(number) => Ok(Value::Float(number)),
                Err(_) => wrong(&value, "a number"),
            },
            (Self::Bytes, value @ Value::Bytes(_)) => Ok(value),
            (Self::Bytes, value) => Ok(Value::Bytes(value.to_text().into_owned().into_bytes())),
            // SQLite takes bytes in any column.
            (_, Value::Bytes(bytes)) => Ok(Value::Text(
                String::from_utf8(bytes).unwrap_or_else(|error| hex(error.as_bytes())),
            )),
            (Self::Date, value) => {
                let text = value.to_text();
                match text.split_at_checked(10) {
                    // The engines would drop the time without a word.
                    Some((day, time)) if time.starts_with(['T', ' ']) && !day.contains(':') => {
                        if time.contains(|c| ('1'..='9').contains(&c)) {
                            return wrong(&value, "a day without a time");
                        }
                        Ok(Value::Text(day.to_owned()))
                    }
                    _ => Ok(Value::Text(text.into_owned())),
                }
            }
            (Self::DateTime | Self::Moment, value) => {
                let zone =
                    self == Self::Moment && !matches!(kind, DriverKind::MySql | DriverKind::ClickHouse);
                let text = value.to_text();
                Ok(Value::Text(
                    moment(&text, zone).unwrap_or_else(|| text.into_owned()),
                ))
            }
            (_, value @ Value::Text(_)) => Ok(value),
            (_, value) => Ok(Value::Text(value.to_text().into_owned())),
        }
    }
}

/// `Decimal32(scale)` and its larger siblings.
fn sized_decimal(digits: u32, numbers: &[u32]) -> Type {
    Type::Decimal(Some((digits, numbers.first().copied().unwrap_or(0))))
}

/// Can `kind` create a column of a type it reported in another database? Not
/// if the type was made by the user, or if its values cannot be written.
pub(crate) fn declared(kind: DriverKind, data_type: &str) -> bool {
    let bare = data_type.trim_end_matches("[]").to_ascii_lowercase();
    let word = bare.split(['(', ' ']).next().unwrap_or_default();
    match kind {
        DriverKind::Postgres => {
            const OTHERS: [&str; 22] = [
                "text", "time", "timetz", "interval", "money", "bit", "name", "oid", "xml", "inet", "cidr",
                "macaddr", "macaddr8", "tsvector", "tsquery", "point", "line", "lseg", "box", "path",
                "polygon", "circle",
            ];
            Type::of(kind, &bare) != Type::Text(None) || OTHERS.contains(&word)
        }
        DriverKind::SqlServer => !matches!(word, "timestamp" | "rowversion"),
        _ => true,
    }
}

/// How to change the values of a column to fit another one, or None to leave them as they are.
pub(crate) fn fitting(from: (DriverKind, &str), to: (DriverKind, &str)) -> Option<Type> {
    let same = from == to || from.0.is_sqlite() && to.0.is_sqlite();
    (!same).then(|| Type::of(to.0, to.1))
}

/// `2026-01-02T03:04:05.6+02` as `2026-01-02 03:04:05.6+02:00`, or in UTC when
/// the column keeps no `zone`. None if it is something else.
pub(crate) fn moment(text: &str, zone: bool) -> Option<String> {
    let (date, rest) = text.split_at_checked(10)?;
    if rest.is_empty() {
        let end = if zone { "+00:00" } else { "" };
        return Some(format!("{date} 00:00:00{end}"));
    }
    let clock = rest.strip_prefix(['T', ' '])?;
    let (clock, offset) = clock.split_at(clock.find(['Z', '+', '-']).unwrap_or(clock.len()));
    let clock = clock.trim_end();
    if offset.is_empty() || offset == "Z" {
        return Some(format!("{date} {clock}{}", if zone { "+00:00" } else { "" }));
    }
    let digits: String = offset.chars().filter(char::is_ascii_digit).collect();
    let part = |range| {
        digits
            .get(range)
            .map_or(Some(0), |part: &str| part.parse::<i32>().ok())
    };
    let (hours, minutes) = (part(0..2)?, part(2..4)?);
    if zone {
        return Some(format!("{date} {clock}{}{hours:02}:{minutes:02}", &offset[..1]));
    }
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let (time, seconds) = clock.split_at_checked(5)?;
    let (hour, minute) = time.split_once(':')?;
    let total = hour.parse::<i32>().ok()? * 60 + minute.parse::<i32>().ok()? - sign * (hours * 60 + minutes);
    let date = match total.div_euclid(24 * 60) {
        0 => date.to_owned(),
        days => next_day(date, days)?,
    };
    let total = total.rem_euclid(24 * 60);
    Some(format!("{date} {:02}:{:02}{seconds}", total / 60, total % 60))
}

/// The day after, or before when `step` is negative.
fn next_day(date: &str, step: i32) -> Option<String> {
    let mut parts = date.split('-').map(str::parse::<i32>);
    let (Some(Ok(mut year)), Some(Ok(mut month)), Some(Ok(day))) = (parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let length = |year: i32, month: i32| match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    };
    let mut day = day + step.signum();
    if day == 0 {
        (year, month) = if month == 1 {
            (year - 1, 12)
        } else {
            (year, month - 1)
        };
        day = length(year, month);
    } else if day > length(year, month) {
        (year, month) = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
        day = 1;
    }
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use DriverKind::*;

    #[test]
    fn types_have_their_equal_in_other_engines() {
        for (from, data_type, to, expected) in [
            (MySql, "tinyint(1)", Postgres, "BOOLEAN"),
            (MySql, "int unsigned", Postgres, "BIGINT"),
            (MySql, "bigint unsigned", SqlServer, "DECIMAL(20,0)"),
            (MySql, "timestamp", Postgres, "TIMESTAMP WITH TIME ZONE"),
            (MySql, "enum('int')", Postgres, "TEXT"),
            (MySql, "longtext", SqlServer, "NVARCHAR(MAX)"),
            (Postgres, "int8", ClickHouse, "Int64"),
            (ClickHouse, "Nullable(Int8)", Postgres, "SMALLINT"),
            (ClickHouse, "LowCardinality(String)", Oracle, "CLOB"),
            (ClickHouse, "Array(Int32)", MySql, "LONGTEXT"),
            (Postgres, "integer[]", MySql, "LONGTEXT"),
            (Postgres, "character varying(20)", Oracle, "VARCHAR2(20 CHAR)"),
            (Postgres, "numeric", SqlServer, "DECIMAL(38,10)"),
            (Postgres, "timestamp without time zone", MySql, "DATETIME(6)"),
            (
                Postgres,
                "timestamp(3) with time zone",
                SqlServer,
                "DATETIMEOFFSET",
            ),
            (Postgres, "interval", DuckDb, "VARCHAR"),
            (Oracle, "NUMBER(9)", Postgres, "INTEGER"),
            (Oracle, "NUMBER(12,2)", MySql, "DECIMAL(12,2)"),
            (Oracle, "NUMBER(*,0)", Postgres, "DECIMAL(38,0)"),
            (Oracle, "DATE", Postgres, "TIMESTAMP"),
            (SqlServer, "float", Postgres, "DOUBLE PRECISION"),
            (SqlServer, "timestamp", Postgres, "BYTEA"),
            (SqlServer, "nvarchar(max)", Postgres, "TEXT"),
            (Sqlite, "VARCHAR(20)", Postgres, "TEXT"),
            (Sqlite, "INTEGER", MySql, "BIGINT"),
            (DuckDb, "UUID", SqlServer, "UNIQUEIDENTIFIER"),
        ] {
            assert_eq!(Type::of(from, data_type).sql(to, false), expected, "{data_type}");
        }
        assert_eq!(Type::of(Postgres, "text").sql(MySql, true), "VARCHAR(255)");
    }

    #[test]
    fn values_fit_the_column_or_say_why_not() {
        let text = |text: &str| Value::Text(text.into());
        let decimal = Type::Decimal(Some((10, 2)));
        for (data_type, kind, value, expected) in [
            (Type::Bool, Postgres, Value::Int(1), Ok(Value::Bool(true))),
            (Type::Int(32), MySql, text("7"), Ok(Value::Int(7))),
            (decimal, MySql, text("1.5000"), Ok(text("1.5000"))),
            (
                decimal,
                MySql,
                text("1.505"),
                Err("1.505 has more than 2 decimals"),
            ),
            (
                Type::Decimal(None),
                Postgres,
                text("1.23456789012345"),
                Ok(text("1.23456789012345")),
            ),
            (decimal, Sqlite, text("0.12"), Ok(text("0.12"))),
            (Type::Text(None), Postgres, Value::Int(7), Ok(text("7"))),
            (
                Type::Bytes,
                Postgres,
                text("é"),
                Ok(Value::Bytes(vec![0xc3, 0xa9])),
            ),
            (
                Type::Date,
                Postgres,
                text("2026-01-02 00:00:00"),
                Ok(text("2026-01-02")),
            ),
        ] {
            let found = data_type.value(kind, value);
            assert_eq!(found, expected.map_err(String::from), "{data_type:?} {kind}");
        }
        assert!(Type::Bool.value(Postgres, Value::Int(2)).is_err());
        assert!(Type::Int(64).value(Postgres, text("1.5")).is_err());
        assert!(Type::Date.value(Postgres, text("2026-01-02 03:00:00")).is_err());
        assert!(Type::Decimal(None)
            .value(Sqlite, text("1234567890123456789"))
            .is_ok());
        assert!(Type::Decimal(None)
            .value(Sqlite, text("1234567.1000000000"))
            .is_ok());
        let long = text("1234567890123456.78");
        assert!(Type::Decimal(None).value(Sqlite, long).is_err());
    }

    #[test]
    fn moments_keep_their_zone_or_move_to_utc() {
        for (text, zoned, utc) in [
            (
                "2026-01-02T03:04:05Z",
                "2026-01-02 03:04:05+00:00",
                "2026-01-02 03:04:05",
            ),
            (
                "2026-01-02 03:04:05.6+02",
                "2026-01-02 03:04:05.6+02:00",
                "2026-01-02 01:04:05.6",
            ),
            (
                "2026-01-01 00:30:00 +01:00",
                "2026-01-01 00:30:00+01:00",
                "2025-12-31 23:30:00",
            ),
            (
                "2024-02-28 23:00:00-0530",
                "2024-02-28 23:00:00-05:30",
                "2024-02-29 04:30:00",
            ),
            (
                "2026-12-31 23:00:00-02",
                "2026-12-31 23:00:00-02:00",
                "2027-01-01 01:00:00",
            ),
            ("2026-01-02", "2026-01-02 00:00:00+00:00", "2026-01-02 00:00:00"),
        ] {
            assert_eq!(moment(text, true).as_deref(), Some(zoned));
            assert_eq!(moment(text, false).as_deref(), Some(utc));
        }
        assert_eq!(moment("infinity", true), None);
    }
}
