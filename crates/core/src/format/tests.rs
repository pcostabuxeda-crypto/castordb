use super::*;
use crate::sql::{tokenize, LexState, TokenKind};

fn upper() -> FormatOptions {
    FormatOptions::default()
}

fn check(sql: &str, options: FormatOptions, expected: &str) {
    let formatted = format(sql, options);
    assert_eq!(formatted, expected, "\n--- got ---\n{formatted}\n");
    assert_same_tokens(sql, &formatted);
    assert_eq!(format(&formatted, options), formatted, "formatting is not stable");
}

/// Formatting only moves whitespace and changes keyword case: the text of
/// every token, and every comment, string and quoted name, is unchanged.
fn assert_same_tokens(before: &str, after: &str) {
    let summary = |sql: &str| {
        let tokens = tokenize(sql, &mut LexState::default());
        let mut text = String::new();
        let mut literals = Vec::new();
        for token in tokens {
            let piece = &sql[token.range];
            match token.kind {
                TokenKind::Keyword => text.push_str(&piece.to_ascii_uppercase()),
                TokenKind::Comment | TokenKind::String | TokenKind::QuotedIdentifier => {
                    text.push_str(piece);
                    literals.push(piece.to_owned());
                }
                _ => text.push_str(piece),
            }
        }
        (text, literals)
    };
    assert_eq!(summary(before), summary(after));
}

#[test]
fn selects_break_into_clauses_and_items() {
    check(
        "select o.id, c.name as customer, count(*) from orders o join customers c on c.id = o.customer_id \
         left outer join order_totals t on t.order_id = o.id and t.total > 0 where o.status = 'paid' and \
         o.total between 10 and 20 or o.id in (1, 2, 3) group by o.id, c.name having count(*) > 1 \
         order by o.id desc limit 10 offset 5",
        upper(),
        "SELECT
  o.id,
  c.name AS customer,
  count(*)
FROM
  orders o
  JOIN customers c ON c.id = o.customer_id
  LEFT OUTER JOIN order_totals t ON t.order_id = o.id
    AND t.total > 0
WHERE
  o.status = 'paid'
  AND o.total BETWEEN 10 AND 20
  OR o.id IN (1, 2, 3)
GROUP BY
  o.id,
  c.name
HAVING
  count(*) > 1
ORDER BY
  o.id DESC
LIMIT 10
OFFSET 5",
    );
}

#[test]
fn lower_case_and_four_spaces() {
    check(
        "SELECT DISTINCT a, b FROM t WHERE a IS DISTINCT FROM b",
        FormatOptions {
            indent: 4,
            keywords: KeywordCase::Lower,
        },
        "select distinct
    a,
    b
from
    t
where
    a is distinct from b",
    );
}

#[test]
fn ctes_and_subqueries_nest() {
    check(
        "with recursive totals as (select order_id, sum(qty) as items from items group by order_id), \
         big as (select * from totals where items > (select avg(items) from totals)) \
         select * from big where exists (select 1 from orders o where o.id = big.order_id)",
        upper(),
        "WITH RECURSIVE
  totals AS (
    SELECT
      order_id,
      sum(qty) AS items
    FROM
      items
    GROUP BY
      order_id
  ),
  big AS (
    SELECT
      *
    FROM
      totals
    WHERE
      items > (
        SELECT
          avg(items)
        FROM
          totals
      )
  )
SELECT
  *
FROM
  big
WHERE
  EXISTS (
    SELECT
      1
    FROM
      orders o
    WHERE
      o.id = big.order_id
  )",
    );
}

#[test]
fn case_expressions_indent_their_branches() {
    check(
        "select id, case when total > 100 then 'large' when total > 10 then 'medium' else 'small' end as size, \
         sum(case when paid then total else 0 end) from orders",
        upper(),
        "SELECT
  id,
  CASE
    WHEN total > 100 THEN 'large'
    WHEN total > 10 THEN 'medium'
    ELSE 'small'
  END AS size,
  sum(CASE WHEN paid THEN total ELSE 0 END)
FROM
  orders",
    );
}

#[test]
fn scripts_keep_one_statement_per_block_with_comments() {
    check(
        "-- Monthly report\ninsert into log (msg) values ('start'); -- first\n\n\n\
         update orders set status = 'paid', paid_at = now() where id = $1;\n\
         /* clean up */\ndelete from log where id < ?",
        upper(),
        "-- Monthly report
INSERT INTO
  log (msg)
VALUES
  ('start'); -- first

UPDATE
  orders
SET
  status = 'paid',
  paid_at = now()
WHERE
  id = $1;

/* clean up */
DELETE FROM
  log
WHERE
  id < ?",
    );
}

#[test]
fn create_table_lists_one_column_per_line() {
    check(
        "create table if not exists items (id integer primary key, name text not null, \
         price numeric(10, 2) check (price >= 0), order_id integer references orders(id) on delete set null)",
        upper(),
        "CREATE TABLE IF NOT EXISTS items (
  id integer PRIMARY KEY,
  name text NOT NULL,
  price numeric(10, 2) CHECK (price >= 0),
  order_id integer REFERENCES orders(id) ON DELETE SET NULL
)",
    );
}

#[test]
fn literals_identifiers_and_dialect_syntax_survive() {
    // PostgreSQL: casts, JSON operators, dollar quotes, escape strings, arrays.
    check(
        "select data->>'name', x::int, arr[1], E'a\\nb', $tag$ keep   THIS $tag$, \"Order\".\"Key\" from t \
         where tags @> array['a'] and a<>-1",
        upper(),
        "SELECT
  data ->> 'name',
  x::int,
  arr[1],
  E'a\\nb',
  $tag$ keep   THIS $tag$,
  \"Order\".\"Key\"
FROM
  t
WHERE
  tags @> array['a']
  AND a <> -1",
    );
    // SQLite: bracket and backtick names, blob literals, upsert.
    check(
        "insert or ignore into [order items] (`unit price`, data) values (1.5, X'00ff') \
         on conflict (id) do update set data = excluded.data",
        upper(),
        "INSERT OR IGNORE INTO
  [order items] (`unit price`, data)
VALUES
  (1.5, X'00ff')
ON CONFLICT (id) DO UPDATE
SET
  data = excluded.data",
    );
}

#[test]
fn keywords_used_as_names_keep_their_case() {
    check(
        "select t.key, key.value from t join key on key.id = t.id",
        upper(),
        "SELECT
  t.key,
  key.value
FROM
  t
  JOIN KEY ON key.id = t.id",
    );
}

#[test]
fn unions_and_signs() {
    check(
        "select - -1, -x union all select 1 - 2, +3",
        upper(),
        "SELECT
  - -1,
  -x
UNION ALL
SELECT
  1 - 2,
  +3",
    );
}

#[test]
fn fragments_and_blank_input() {
    assert_eq!(format("   \n", upper()), "   \n");
    check("a, b from t", upper(), "a, b\nFROM\n  t");
    check("where (a or b", upper(), "WHERE\n  (a OR b");
    check("select 'unterminated", upper(), "SELECT\n  'unterminated");
    assert_eq!(format("select 1\n", upper()), "SELECT\n  1\n");
    // Windows line endings: no stray `\r` is left after a line comment.
    assert_eq!(
        format("select 1 -- one\r\nfrom t\r\n", upper()),
        "SELECT\n  1 -- one\nFROM\n  t\n"
    );
}

#[test]
fn oracle_blocks_and_quotes_survive() {
    check(
        "begin x := 2**3; end;\n/\nselect q'[it's; -- fine]' from dual where a ^= 1/2",
        upper(),
        "BEGIN x := 2 ** 3;\n\nEND;\n/\n\nSELECT\n  q'[it's; -- fine]'\nFROM\n  dual\nWHERE\n  a ^= 1 / 2",
    );
}
