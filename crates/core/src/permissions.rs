//! Users and roles of the server, and what each one can do on every table.
//! It only reads, and never the columns that hold passwords or their hashes.

use std::collections::HashSet;

use crate::browse::literal;
use crate::query::QueryOptions;
use crate::types::Row;
use crate::{DatabaseDriver, DbError, DriverKind, TableInfo, TableRef};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// As the server writes it. MySQL adds the host: `'ana'@'%'`.
    pub name: String,
    pub role: bool,
    /// What gives it more or less than its permissions say, like `superuser`.
    pub note: String,
    /// The roles given to it directly.
    pub member_of: Vec<String>,
    /// The one this connection uses.
    pub current: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Accounts {
    pub list: Vec<Account>,
    /// What this connection has no permission to see.
    pub hidden: Option<&'static str>,
}

/// How much of a table an action reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Nothing,
    SomeColumns,
    Everything,
}

/// What one account can do, by itself and through its roles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub actions: &'static [&'static str],
    /// Each table with one [`Reach`] per action.
    pub tables: Vec<(TableRef, Vec<Reach>)>,
}

/// SQLite and DuckDB files have no users.
pub fn available(kind: DriverKind) -> bool {
    !actions(kind).is_empty()
}

fn actions(kind: DriverKind) -> &'static [&'static str] {
    match kind {
        DriverKind::Sqlite | DriverKind::LibSql | DriverKind::DuckDb => &[],
        // Only the owner of a table alters or drops it.
        DriverKind::Postgres => &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "TRUNCATE",
            "REFERENCES",
            "TRIGGER",
            "ALTER",
        ],
        DriverKind::MySql => &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "ALTER",
            "DROP",
            "INDEX",
            "REFERENCES",
            "TRIGGER",
        ],
        DriverKind::SqlServer => &["SELECT", "INSERT", "UPDATE", "DELETE", "REFERENCES", "ALTER"],
        DriverKind::Oracle => &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "REFERENCES",
            "INDEX",
            "ALTER",
            "DROP",
        ],
        DriverKind::ClickHouse => &[
            "SELECT",
            "INSERT",
            "ALTER UPDATE",
            "ALTER DELETE",
            "ALTER TABLE",
            "TRUNCATE",
            "DROP TABLE",
        ],
    }
}

/// The users and roles of the server, without those it creates for itself.
pub async fn accounts(driver: &dyn DatabaseDriver) -> Result<Accounts, DbError> {
    let kind = driver.kind();
    let hidden = hidden(driver).await?;
    // Each one gives: name, role, note and current.
    let sql = match kind {
        DriverKind::Sqlite | DriverKind::LibSql | DriverKind::DuckDb => return Ok(Accounts::default()),
        DriverKind::Postgres => {
            "SELECT rolname::text, CASE WHEN rolcanlogin THEN '' ELSE '1' END,
                    concat_ws(', ', CASE WHEN rolsuper THEN 'superuser' END,
                                    CASE WHEN NOT rolinherit THEN 'uses its roles only after SET ROLE' END),
                    CASE WHEN rolname = current_user THEN '1' ELSE '' END
             FROM pg_catalog.pg_roles WHERE rolname !~ '^pg_'"
        }
        DriverKind::MySql => {
            "SELECT CAST(g.GRANTEE AS CHAR), '', '',
                    CASE WHEN CAST(g.GRANTEE AS CHAR) = CONCAT('''', SUBSTRING_INDEX(CURRENT_USER(), '@', 1), '''@''',
                              SUBSTRING_INDEX(CURRENT_USER(), '@', -1), '''') THEN '1' ELSE '' END
             FROM (SELECT GRANTEE FROM information_schema.USER_PRIVILEGES
                   UNION SELECT GRANTEE FROM information_schema.SCHEMA_PRIVILEGES
                   UNION SELECT GRANTEE FROM information_schema.TABLE_PRIVILEGES
                   UNION SELECT GRANTEE FROM information_schema.COLUMN_PRIVILEGES) g
             WHERE g.GRANTEE NOT LIKE '''mysql.%' AND g.GRANTEE NOT LIKE '''mariadb.sys%'"
        }
        DriverKind::SqlServer => {
            "SELECT name, CASE WHEN type IN ('R', 'A') THEN '1' ELSE '' END,
                    CASE WHEN name = 'dbo' THEN 'owner of the database'
                         WHEN name = 'public' THEN 'every user has it'
                         WHEN type IN ('S', 'U') AND IS_SRVROLEMEMBER('sysadmin', SUSER_SNAME(sid)) = 1
                           THEN 'sysadmin'
                         ELSE '' END,
                    CASE WHEN name = USER_NAME() THEN '1' ELSE '' END
             FROM sys.database_principals
             WHERE type NOT IN ('C', 'K') AND is_fixed_role = 0
               AND name NOT IN ('sys', 'INFORMATION_SCHEMA') AND name NOT LIKE '##%'"
        }
        DriverKind::Oracle if hidden.is_none() => {
            "SELECT username, '', '', CASE WHEN username = USER THEN '1' END FROM all_users
             WHERE oracle_maintained = 'N' OR username = USER
             UNION ALL SELECT role, '1', '', '' FROM dba_roles WHERE oracle_maintained = 'N'"
        }
        DriverKind::Oracle => {
            "SELECT username, '', '', CASE WHEN username = USER THEN '1' END FROM all_users
             WHERE oracle_maintained = 'N' OR username = USER"
        }
        DriverKind::ClickHouse if hidden.is_none() => {
            "SELECT name, '', '', if(name = currentUser(), '1', '') FROM system.users
             UNION ALL SELECT name, '1', '', '' FROM system.roles"
        }
        DriverKind::ClickHouse => {
            "SELECT currentUser(), '', '', '1' UNION ALL SELECT arrayJoin(enabledRoles()), '1', '', ''"
        }
    };
    let rows = rows(driver, sql.to_owned()).await?;
    let members = members(driver, hidden.is_none()).await?;
    let mut list: Vec<Account> = rows
        .iter()
        .map(|row| Account {
            name: account_name(kind, row),
            role: flag(row, 1),
            note: text(row, 2),
            member_of: Vec::new(),
            current: flag(row, 3),
        })
        .collect();
    for (member, role) in members {
        // MySQL does not list roles without permissions, nor says which ones are roles.
        if kind == DriverKind::MySql {
            match list.iter_mut().find(|account| account.name == role) {
                Some(account) => account.role = true,
                None => list.push(Account {
                    name: role.clone(),
                    role: true,
                    note: String::new(),
                    member_of: Vec::new(),
                    current: false,
                }),
            }
        }
        if let Some(account) = list.iter_mut().find(|account| account.name == member) {
            account.member_of.push(role);
        }
    }
    list.sort_by_cached_key(|account| account.name.to_lowercase());
    Ok(Accounts { list, hidden })
}

/// MariaDB writes the role `readers` in some places as `'readers'@''`.
fn account_name(kind: DriverKind, row: &Row) -> String {
    let name = text(row, 0);
    let role = name.strip_prefix('\'').and_then(|name| name.strip_suffix("'@''"));
    match role {
        Some(role) if kind == DriverKind::MySql && !role.is_empty() => role.to_owned(),
        _ => name,
    }
}

/// What `account` can do on each table that this connection sees.
pub async fn access(driver: &dyn DatabaseDriver, account: &str) -> Result<Access, DbError> {
    let kind = driver.kind();
    let actions = actions(kind);
    if kind == DriverKind::Postgres {
        return postgres(driver, account, actions).await;
    }
    let grants = if kind == DriverKind::ClickHouse {
        clickhouse(driver, account).await?
    } else {
        let all = hidden(driver).await?.is_none();
        let who = with_roles(account, &members(driver, all).await?);
        let mut grants = grants(driver, all).await?;
        grants.retain(|grant| who.contains(&grant.who));
        grants
    };
    let tables = driver
        .list_tables()
        .await?
        .into_iter()
        .map(|TableInfo { table, .. }| {
            let owner = kind == DriverKind::Oracle && table.schema.as_deref() == Some(account);
            let reaches = actions.iter().map(|action| match owner {
                true => Reach::Everything,
                false => reach(kind, &grants, action, &table),
            });
            (table.clone(), reaches.collect())
        });
    Ok(Access {
        actions,
        tables: tables.collect(),
    })
}

/// PostgreSQL works it out for any role, and lets every user ask.
async fn postgres(
    driver: &dyn DatabaseDriver,
    account: &str,
    actions: &'static [&'static str],
) -> Result<Access, DbError> {
    let mut columns = String::new();
    for action in actions {
        let whole = match *action {
            "ALTER" => "pg_has_role(r.oid, c.relowner, 'USAGE')".to_owned(),
            _ => format!("has_table_privilege(r.oid, c.oid, '{action}')"),
        };
        let some = match *action {
            "SELECT" | "INSERT" | "UPDATE" | "REFERENCES" => {
                format!("WHEN has_any_column_privilege(r.oid, c.oid, '{action}') THEN '1'")
            }
            _ => String::new(),
        };
        // Without USAGE on the schema, the permissions on its tables are of no use.
        columns += &format!(
            ", CASE WHEN NOT has_schema_privilege(r.oid, n.oid, 'USAGE') THEN '' WHEN {whole} THEN '2' {some} ELSE '' END"
        );
    }
    let account = literal(driver.kind(), account).map_err(|error| DbError::InvalidConfig(error.into()))?;
    let sql = format!(
        "SELECT n.nspname::text, c.relname::text{columns}
         FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         JOIN pg_catalog.pg_roles r ON r.rolname = {account}
         WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f')
           AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname !~ '^pg_(toast|temp)'
         ORDER BY 1, 2"
    );
    let rows = rows(driver, sql).await?;
    let tables = rows.iter().map(|row| {
        let table = TableRef {
            schema: Some(text(row, 0)),
            name: text(row, 1),
        };
        let reaches = (0..actions.len()).map(|at| match text(row, at + 2).as_str() {
            "2" => Reach::Everything,
            "1" => Reach::SomeColumns,
            _ => Reach::Nothing,
        });
        (table, reaches.collect())
    });
    Ok(Access {
        actions,
        tables: tables.collect(),
    })
}

/// The grants of `account` and its roles on the current database.
/// `system.grants` would be easier to read, but it hides the `*` of `shop*`.
async fn clickhouse(driver: &dyn DatabaseDriver, account: &str) -> Result<Vec<Grant>, DbError> {
    let current = rows(driver, "SELECT currentDatabase()".into()).await?;
    let database = current.first().map(|row| text(row, 0)).unwrap_or_default();
    let mut found = Vec::new();
    let mut names = vec![account.to_owned()];
    let mut next = 0;
    while let Some(name) = names.get(next).cloned() {
        next += 1;
        let sql = format!("SHOW GRANTS FOR {}", driver.kind().quote(&name));
        for row in rows(driver, sql).await? {
            let (grants, roles) = parse(&name, &text(&row, 0));
            found.extend(grants);
            for role in roles {
                if !names.contains(&role) {
                    names.push(role);
                }
            }
        }
    }
    found.retain(|grant| fits(&database, &grant.schema));
    Ok(found)
}

/// Reads a line of ClickHouse's `SHOW GRANTS`: permissions or roles.
fn parse(who: &str, line: &str) -> (Vec<Grant>, Vec<String>) {
    let words = words(line);
    let find = |options: &[&str]| {
        words
            .iter()
            .position(|(word, quoted)| !quoted && options.contains(&word.as_str()))
            .unwrap_or(words.len())
    };
    let (on, to) = (find(&["ON"]), find(&["TO", "FROM"]));
    let is = |(word, quoted): &(String, bool), sign: &str| !quoted && word == sign;
    let list = words.get(1..on.min(to)).unwrap_or_default();
    if on >= to {
        let names = list.iter().filter(|word| !is(word, ","));
        return (Vec::new(), names.map(|(name, _)| name.clone()).collect());
    }
    let object = words.get(on + 1..to).unwrap_or_default();
    let mut parts = object.split(|word| is(word, ".")).map(|part| {
        let name: String = part.iter().map(|(word, _)| word.as_str()).collect();
        if name == "*" {
            String::new()
        } else {
            name
        }
    });
    let schema = parts.next().unwrap_or_default();
    let table = parts.next().unwrap_or_default();
    let mut grants = Vec::new();
    let mut action = String::new();
    let (mut columns, mut inside) = (false, false);
    for word in list.iter().chain([&(",".to_owned(), false)]) {
        if is(word, "(") {
            (columns, inside) = (true, true);
        } else if is(word, ")") {
            inside = false;
        } else if inside {
            continue;
        } else if is(word, ",") {
            grants.push(Grant {
                who: who.to_owned(),
                action: std::mem::take(&mut action),
                schema: schema.clone(),
                table: table.clone(),
                columns,
                denied: words.first().is_some_and(|word| is(word, "REVOKE")),
            });
            columns = false;
        } else {
            if !action.is_empty() {
                action.push(' ');
            }
            action += &word.0;
        }
    }
    (grants, Vec::new())
}

/// The names and signs of `line`, and whether each one was between backquotes.
fn words(line: &str) -> Vec<(String, bool)> {
    let mut words = Vec::new();
    let mut plain = String::new();
    let mut chars = line.chars();
    while let Some(char) = chars.next() {
        if !(char.is_whitespace() || "`(),.*".contains(char)) {
            plain.push(char);
            continue;
        }
        if !plain.is_empty() {
            words.push((std::mem::take(&mut plain), false));
        }
        if char == '`' {
            let mut name = String::new();
            while let Some(char) = chars.next().filter(|char| *char != '`') {
                match char {
                    '\\' => name.extend(chars.next()),
                    _ => name.push(char),
                }
            }
            words.push((name, true));
        } else if !char.is_whitespace() {
            words.push((char.to_string(), false));
        }
    }
    if !plain.is_empty() {
        words.push((plain, false));
    }
    words
}

/// What the server keeps from this connection, if anything.
async fn hidden(driver: &dyn DatabaseDriver) -> Result<Option<&'static str>, DbError> {
    let (sql, message) = match driver.kind() {
        DriverKind::ClickHouse => {
            let sql = "SELECT (SELECT count() FROM system.users) + (SELECT count() FROM system.roles)
                              + (SELECT count() FROM system.role_grants)";
            // It has no other way to ask in its older versions.
            let refused = rows(driver, sql.into()).await.is_err();
            return Ok(refused.then_some(
                "This account only sees itself and its roles. To see every user, it needs SHOW ACCESS and SELECT on system.*.",
            ));
        }
        DriverKind::MySql => (
            "SELECT CASE WHEN COUNT(*) > 0 THEN '1' ELSE '' END FROM information_schema.TABLES
             WHERE TABLE_SCHEMA = 'mysql' AND TABLE_NAME = 'user'",
            "This account only sees itself, without what its roles add. To see every user, it needs SELECT on the mysql database.",
        ),
        DriverKind::SqlServer => (
            "SELECT CASE WHEN HAS_PERMS_BY_NAME(DB_NAME(), 'DATABASE', 'VIEW DEFINITION') = 1 THEN '1' ELSE '' END",
            "This account does not see every user and permission. It needs VIEW DEFINITION on the database.",
        ),
        DriverKind::Oracle => (
            "SELECT CASE WHEN COUNT(*) = 5 THEN '1' END FROM all_views WHERE owner = 'SYS'
               AND view_name IN ('DBA_ROLES', 'DBA_ROLE_PRIVS', 'DBA_SYS_PRIVS', 'DBA_TAB_PRIVS', 'DBA_COL_PRIVS')",
            "This account does not see the roles and permissions of others. It needs SELECT_CATALOG_ROLE.",
        ),
        _ => return Ok(None),
    };
    let rows = rows(driver, sql.to_owned()).await?;
    if !rows.first().is_some_and(|row| flag(row, 0)) {
        return Ok(Some(message));
    }
    if driver.kind() == DriverKind::MySql {
        let sql = "SHOW VARIABLES LIKE 'partial_revokes'";
        let revokes = self::rows(driver, sql.into()).await?;
        if revokes.first().is_some_and(|row| text(row, 1) == "ON") {
            return Ok(Some(
                "This server has partial_revokes on, and CastorDB does not read those: an account may have less than shown.",
            ));
        }
    }
    Ok(None)
}

/// Who has each role, as pairs of member and role.
async fn members(driver: &dyn DatabaseDriver, all: bool) -> Result<Vec<(String, String)>, DbError> {
    let sql = match driver.kind() {
        DriverKind::Sqlite | DriverKind::LibSql | DriverKind::DuckDb => return Ok(Vec::new()),
        DriverKind::Postgres => {
            "SELECT m.rolname::text, r.rolname::text FROM pg_catalog.pg_auth_members a
             JOIN pg_catalog.pg_roles m ON m.oid = a.member JOIN pg_catalog.pg_roles r ON r.oid = a.roleid
             GROUP BY 1, 2"
        }
        DriverKind::MySql => {
            // MySQL 8 and MariaDB have different tables, and MySQL 5.7 has no roles.
            let found = rows(
                driver,
                "SELECT CAST(TABLE_NAME AS CHAR) FROM information_schema.TABLES
                 WHERE TABLE_SCHEMA = 'mysql' AND TABLE_NAME IN ('role_edges', 'roles_mapping')"
                    .into(),
            )
            .await?;
            match found.first().map(|row| text(row, 0)).as_deref() {
                Some("role_edges") => {
                    "SELECT CAST(CONCAT('''', TO_USER, '''@''', TO_HOST, '''') AS CHAR),
                            CAST(CONCAT('''', FROM_USER, '''@''', FROM_HOST, '''') AS CHAR)
                     FROM mysql.role_edges"
                }
                Some(_) => {
                    "SELECT CAST(CASE WHEN Host = '' THEN User ELSE CONCAT('''', User, '''@''', Host, '''') END AS CHAR),
                            CAST(Role AS CHAR)
                     FROM mysql.roles_mapping WHERE User NOT IN ('', 'mariadb.sys')"
                }
                None => return Ok(Vec::new()),
            }
        }
        DriverKind::SqlServer => {
            "SELECT m.name, r.name FROM sys.database_role_members a
             JOIN sys.database_principals m ON m.principal_id = a.member_principal_id
             JOIN sys.database_principals r ON r.principal_id = a.role_principal_id"
        }
        DriverKind::Oracle if all => "SELECT grantee, granted_role FROM dba_role_privs",
        DriverKind::Oracle => {
            "SELECT username, granted_role FROM user_role_privs
             UNION SELECT role, granted_role FROM role_role_privs"
        }
        DriverKind::ClickHouse if all => {
            "SELECT coalesce(user_name, role_name, ''), granted_role_name FROM system.role_grants"
        }
        DriverKind::ClickHouse => {
            let current = rows(driver, "SELECT currentUser()".into()).await?;
            let name = current.first().map(|row| text(row, 0)).unwrap_or_default();
            let lines = rows(driver, "SHOW GRANTS".into()).await?;
            let roles = lines.iter().flat_map(|row| parse(&name, &text(row, 0)).1);
            return Ok(roles.map(|role| (name.clone(), role)).collect());
        }
    };
    let rows = rows(driver, sql.to_owned()).await?;
    let mut pairs: Vec<_> = rows.iter().map(|row| (text(row, 0), text(row, 1))).collect();
    pairs.sort();
    pairs.dedup();
    Ok(pairs)
}

/// A permission given to one account. Empty names mean all of them.
#[derive(Debug, Clone, Default)]
struct Grant {
    who: String,
    action: String,
    schema: String,
    table: String,
    columns: bool,
    /// It takes the permission away.
    denied: bool,
}

/// Those that can matter for the tables that the explorer shows.
async fn grants(driver: &dyn DatabaseDriver, all: bool) -> Result<Vec<Grant>, DbError> {
    let schemas = "SELECT grantee, privilege, schema, '', '', '' FROM dba_schema_privs";
    // Each one gives: who, action, schema, table, columns and denied.
    let sql = match driver.kind() {
        DriverKind::Sqlite
        | DriverKind::LibSql
        | DriverKind::DuckDb
        | DriverKind::Postgres
        | DriverKind::ClickHouse => return Ok(Vec::new()),
        // Only the current database, so its name is not needed.
        DriverKind::MySql => {
            "SELECT CAST(GRANTEE AS CHAR), CAST(PRIVILEGE_TYPE AS CHAR), '', '', '', ''
             FROM information_schema.USER_PRIVILEGES
             UNION ALL SELECT CAST(GRANTEE AS CHAR), CAST(PRIVILEGE_TYPE AS CHAR), '', '', '', ''
             FROM information_schema.SCHEMA_PRIVILEGES WHERE DATABASE() LIKE TABLE_SCHEMA
             UNION ALL SELECT CAST(GRANTEE AS CHAR), CAST(PRIVILEGE_TYPE AS CHAR), '', CAST(TABLE_NAME AS CHAR), '', ''
             FROM information_schema.TABLE_PRIVILEGES WHERE TABLE_SCHEMA = DATABASE()
             UNION ALL SELECT CAST(GRANTEE AS CHAR), CAST(PRIVILEGE_TYPE AS CHAR), '', CAST(TABLE_NAME AS CHAR), '1', ''
             FROM information_schema.COLUMN_PRIVILEGES WHERE TABLE_SCHEMA = DATABASE()"
        }
        DriverKind::SqlServer => {
            "SELECT USER_NAME(p.grantee_principal_id), CAST(p.permission_name AS nvarchar(128)),
                    COALESCE(s.name, OBJECT_SCHEMA_NAME(o.object_id), ''), COALESCE(o.name, ''),
                    CASE WHEN p.class = 1 AND p.minor_id <> 0 THEN '1' ELSE '' END,
                    CASE WHEN p.state = 'D' THEN '1' ELSE '' END
             FROM sys.database_permissions p
             LEFT JOIN sys.schemas s ON p.class = 3 AND s.schema_id = p.major_id
             LEFT JOIN sys.objects o ON p.class = 1 AND o.object_id = p.major_id
             WHERE p.class = 0 OR s.schema_id IS NOT NULL OR o.type IN ('U', 'V')
             UNION ALL SELECT USER_NAME(COALESCE(o.principal_id, s.principal_id)), 'OWNER', s.name, o.name, '', ''
             FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id WHERE o.type IN ('U', 'V')
             UNION ALL SELECT name, 'OWNER', '', '', '', '' FROM sys.database_principals
             WHERE name = 'dbo' OR (type IN ('S', 'U') AND IS_SRVROLEMEMBER('sysadmin', SUSER_SNAME(sid)) = 1)
             UNION ALL SELECT who, act, '', '', '', denied FROM (VALUES
               ('db_owner', 'CONTROL', ''), ('db_ddladmin', 'ALTER', ''), ('db_datareader', 'SELECT', ''),
               ('db_datawriter', 'INSERT', ''), ('db_datawriter', 'UPDATE', ''), ('db_datawriter', 'DELETE', ''),
               ('db_denydatareader', 'SELECT', '1'), ('db_denydatawriter', 'INSERT', '1'),
               ('db_denydatawriter', 'UPDATE', '1'), ('db_denydatawriter', 'DELETE', '1')) f(who, act, denied)"
        }
        DriverKind::Oracle if all => {
            "SELECT grantee, privilege, '', '', '', '' FROM dba_sys_privs WHERE privilege LIKE '% ANY %'
             UNION ALL SELECT p.grantee, p.privilege, p.owner, p.table_name, '', '' FROM dba_tab_privs p
             WHERE p.owner IN (SELECT username FROM all_users WHERE oracle_maintained = 'N')
             UNION ALL SELECT p.grantee, p.privilege, p.owner, p.table_name, '1', '' FROM dba_col_privs p
             WHERE p.owner IN (SELECT username FROM all_users WHERE oracle_maintained = 'N')"
        }
        DriverKind::Oracle => {
            "SELECT username, privilege, '', '', '', '' FROM user_sys_privs WHERE privilege LIKE '% ANY %'
             UNION ALL SELECT role, privilege, '', '', '', '' FROM role_sys_privs WHERE privilege LIKE '% ANY %'
             UNION ALL SELECT p.grantee, p.privilege, p.table_schema, p.table_name, '', '' FROM all_tab_privs p
             WHERE p.table_schema IN (SELECT username FROM all_users WHERE oracle_maintained = 'N')
             UNION ALL SELECT p.grantee, p.privilege, p.table_schema, p.table_name, '1', '' FROM all_col_privs p
             WHERE p.table_schema IN (SELECT username FROM all_users WHERE oracle_maintained = 'N')"
        }
    };
    let mut found = rows(driver, sql.to_owned()).await?;
    if driver.kind() == DriverKind::Oracle && all {
        // Oracle 23 can give a permission on a whole schema. Older ones have no such view.
        let exists = "SELECT 1 FROM all_views WHERE owner = 'SYS' AND view_name = 'DBA_SCHEMA_PRIVS'";
        if !rows(driver, exists.into()).await?.is_empty() {
            found.extend(rows(driver, schemas.into()).await?);
        }
    }
    Ok(found
        .iter()
        .map(|row| Grant {
            who: account_name(driver.kind(), row),
            action: text(row, 1),
            schema: text(row, 2),
            table: text(row, 3),
            columns: flag(row, 4),
            denied: flag(row, 5),
        })
        .collect())
}

/// `account`, its roles, the roles of those, and what everybody has.
fn with_roles(account: &str, members: &[(String, String)]) -> HashSet<String> {
    let mut found: HashSet<String> = ["public", "PUBLIC", account].map(str::to_owned).into();
    let mut next = vec![account.to_owned()];
    while let Some(name) = next.pop() {
        for (_, role) in members.iter().filter(|(member, _)| *member == name) {
            if found.insert(role.clone()) {
                next.push(role.clone());
            }
        }
    }
    found
}

/// Whether `pattern` is `name`, starts it with a `*`, or is empty.
fn fits(name: &str, pattern: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(start) => name.starts_with(start),
        None => pattern.is_empty() || name == pattern,
    }
}

fn reach(kind: DriverKind, grants: &[Grant], action: &str, table: &TableRef) -> Reach {
    let named = |name: &str, pattern: &str| match kind {
        DriverKind::ClickHouse => fits(name, pattern),
        _ => pattern.is_empty() || name == pattern,
    };
    let about: Vec<&Grant> = grants
        .iter()
        .filter(|grant| {
            covers(kind, &grant.action, action)
                // Without a schema, the grants are already those of the current database.
                && table.schema.as_deref().is_none_or(|schema| named(schema, &grant.schema))
                && named(&table.name, &grant.table)
        })
        .collect();
    if kind == DriverKind::ClickHouse {
        // For each account the most precise one decides: it can give all but a table.
        let precise = |name: &str| match name.strip_suffix('*') {
            Some(start) => start.len() * 2,
            None if name.is_empty() => 0,
            None => name.len() * 2 + 1,
        };
        let whole = about.iter().filter(|grant| {
            let level = |grant: &Grant| (precise(&grant.schema), precise(&grant.table));
            let better =
                |other: &&Grant| !other.columns && other.who == grant.who && level(other) > level(grant);
            !grant.columns && !grant.denied && !about.iter().any(better)
        });
        let less = |grant: &Grant| {
            let mut others = about.iter();
            others.any(|other| other.columns && other.denied && other.who == grant.who)
        };
        let (some, all) = whole.fold((false, false), |(_, all), grant| (true, all || !less(grant)));
        return if all {
            Reach::Everything
        } else if some || about.iter().any(|grant| grant.columns && !grant.denied) {
            Reach::SomeColumns
        } else {
            Reach::Nothing
        };
    }
    let any = |columns, denied| {
        about
            .iter()
            .any(|grant| grant.columns == columns && grant.denied == denied)
    };
    if about.iter().any(|grant| grant.action == "OWNER") {
        Reach::Everything
    } else if any(false, true) {
        Reach::Nothing
    } else if any(false, false) && !any(true, true) {
        Reach::Everything
    } else if any(false, false) || any(true, false) {
        Reach::SomeColumns
    } else {
        Reach::Nothing
    }
}

/// Whether having `granted` allows `action`.
fn covers(kind: DriverKind, granted: &str, action: &str) -> bool {
    granted == action
        || match kind {
            DriverKind::SqlServer => matches!(granted, "OWNER" | "CONTROL"),
            DriverKind::Oracle => matches!(
                (granted, action),
                ("READ" | "READ ANY TABLE" | "SELECT ANY TABLE", "SELECT")
                    | ("INSERT ANY TABLE", "INSERT")
                    | ("UPDATE ANY TABLE", "UPDATE")
                    | ("DELETE ANY TABLE", "DELETE")
                    | ("ALTER ANY TABLE", "ALTER")
                    | ("DROP ANY TABLE", "DROP")
                    | ("CREATE ANY INDEX", "INDEX")
            ),
            DriverKind::ClickHouse => match granted {
                "ALL" => true,
                "ALTER" | "ALTER TABLE" => action.starts_with("ALTER"),
                "DROP" => action == "DROP TABLE",
                _ => false,
            },
            _ => false,
        }
}

async fn rows(driver: &dyn DatabaseDriver, sql: String) -> Result<Vec<Row>, DbError> {
    let mut cursor = driver.execute(sql, QueryOptions::new(crate::DEFAULT_PAGE_SIZE));
    let mut rows = Vec::new();
    while let Some(page) = cursor.next_page().await? {
        rows.extend(page.rows);
    }
    Ok(rows)
}

fn text(row: &Row, index: usize) -> String {
    match row.get(index) {
        // Oracle has no empty text.
        None | Some(crate::Value::Null) => String::new(),
        Some(value) => value.to_text().into_owned(),
    }
}

fn flag(row: &Row, index: usize) -> bool {
    text(row, index) == "1"
}

#[cfg(test)]
mod tests {
    use super::Reach::{Everything, Nothing, SomeColumns};
    use super::*;

    fn grant(who: &str, action: &str, table: &str) -> Grant {
        let (schema, table) = table.split_once('.').unwrap_or(("", table));
        Grant {
            who: who.into(),
            action: action.into(),
            schema: schema.into(),
            table: table.into(),
            ..Grant::default()
        }
    }

    fn denied(grant: Grant) -> Grant {
        Grant {
            denied: true,
            ..grant
        }
    }

    fn column(grant: Grant) -> Grant {
        Grant {
            columns: true,
            ..grant
        }
    }

    fn on(schema: &str, name: &str) -> TableRef {
        TableRef {
            schema: (!schema.is_empty()).then(|| schema.into()),
            name: name.into(),
        }
    }

    #[test]
    fn roles_bring_their_own_roles() {
        let pairs = [
            ("ana", "sales"),
            ("sales", "read"),
            ("read", "sales"),
            ("bob", "admin"),
        ];
        let members = pairs.map(|(member, role)| (member.to_owned(), role.to_owned()));
        let found = with_roles("ana", &members);
        for name in ["ana", "sales", "read", "public"] {
            assert!(found.contains(name), "{name}");
        }
        assert!(!found.contains("admin"));
    }

    #[test]
    fn a_denied_permission_wins_in_sql_server_except_for_the_owner() {
        let kind = DriverKind::SqlServer;
        let orders = on("shop", "orders");
        let mut grants = vec![
            grant("role", "SELECT", "shop."),
            column(grant("ana", "UPDATE", "shop.orders")),
        ];
        let read = |grants: &[Grant]| reach(kind, grants, "SELECT", &orders);
        assert_eq!(read(&grants), Everything);
        assert_eq!(reach(kind, &grants, "SELECT", &on("other", "orders")), Nothing);
        assert_eq!(reach(kind, &grants, "UPDATE", &orders), SomeColumns);
        assert_eq!(reach(kind, &grants, "DELETE", &orders), Nothing);
        grants.push(denied(column(grant("ana", "SELECT", "shop.orders"))));
        assert_eq!(read(&grants), SomeColumns);
        grants.push(denied(grant("ana", "SELECT", "shop.orders")));
        assert_eq!(read(&grants), Nothing);
        grants.push(grant("ana", "OWNER", "shop.orders"));
        assert_eq!(read(&grants), Everything);
    }

    #[test]
    fn the_most_precise_grant_decides_in_clickhouse() {
        let kind = DriverKind::ClickHouse;
        let grants = [
            grant("ana", "SELECT", ""),
            denied(grant("ana", "SELECT", "shop.")),
            grant("ana", "SELECT", "shop.orders"),
            grant("ana", "INSERT", "shop.log*"),
            grant("ana", "ALTER", ""),
            denied(grant("ana", "ALTER DELETE", "shop.orders")),
            column(grant("ana", "INSERT", "shop.orders")),
        ];
        let can = |action, name| reach(kind, &grants, action, &on("", name));
        assert_eq!(can("SELECT", "orders"), Everything);
        assert_eq!(can("SELECT", "people"), Nothing);
        assert_eq!(can("INSERT", "logs_2026"), Everything);
        assert_eq!(can("INSERT", "orders"), SomeColumns);
        assert_eq!(can("ALTER UPDATE", "orders"), Everything);
        assert_eq!(can("ALTER DELETE", "orders"), Nothing);
        // What one role has not, another can give.
        let two = [
            denied(grant("a", "SELECT", "shop.orders")),
            grant("b", "SELECT", ""),
        ];
        assert_eq!(reach(kind, &two, "SELECT", &on("", "orders")), Everything);
    }

    #[test]
    fn clickhouse_grants_are_read_from_their_sql() {
        let line = "GRANT SELECT(id, `we (ird`), ALTER UPDATE ON `a ON b`*.`t.\\`x` TO ana WITH GRANT OPTION";
        let (grants, roles) = parse("ana", line);
        assert!(roles.is_empty());
        let found: Vec<_> = grants
            .iter()
            .map(|grant| (grant.action.as_str(), grant.columns))
            .collect();
        assert_eq!(found, [("SELECT", true), ("ALTER UPDATE", false)]);
        assert_eq!(
            (grants[0].schema.as_str(), grants[1].table.as_str()),
            ("a ON b*", "t.`x")
        );
        let (grants, _) = parse("ana", "REVOKE SELECT ON shop.* FROM ana");
        assert!(grants[0].denied && grants[0].table.is_empty());
        let (grants, _) = parse("ana", "GRANT ALL ON *.* TO ana");
        assert_eq!(
            (grants[0].action.as_str(), grants[0].schema.as_str()),
            ("ALL", "")
        );
        let (grants, roles) = parse("ana", "GRANT readers, `role ON x` TO ana WITH ADMIN OPTION");
        assert!(grants.is_empty());
        assert_eq!(roles, ["readers", "role ON x"]);
        assert_eq!(parse("ana", "GRANT").0.len(), 0);
    }

    #[test]
    fn oracle_permissions_on_any_table_count() {
        let grants = [
            grant("role", "SELECT ANY TABLE", ""),
            grant("ana", "DROP ANY TABLE", "SHOP."),
        ];
        let can = |action, schema| reach(DriverKind::Oracle, &grants, action, &on(schema, "ORDERS"));
        assert_eq!(can("SELECT", "OTHER"), Everything);
        assert_eq!(can("INSERT", "OTHER"), Nothing);
        assert_eq!(can("DROP", "SHOP"), Everything);
        assert_eq!(can("DROP", "OTHER"), Nothing);
    }
}
