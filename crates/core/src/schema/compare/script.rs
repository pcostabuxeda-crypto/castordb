//! Writes the SQL that gives the second of two compared databases the tables
//! and columns of the first. It only writes the script: nothing runs here.

use super::{index, pairs, Field, Names, Table};
use crate::convert::Type;
use crate::design::{self, Column, Design};
use crate::engine::EngineHandle;
use crate::schema::{Link, Schema};
use crate::structure::{self, Structure};
use crate::{backup, sync, transfer, DbError, DriverKind, TableRef};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Clone)]
pub struct Side {
    pub engine: EngineHandle,
    pub kind: DriverKind,
    pub schema: Arc<Schema>,
}

/// The parts of the script, in the order that they run.
#[derive(Default)]
struct Script {
    notes: Vec<String>,
    /// Outside the transaction.
    first: Vec<String>,
    before: Vec<String>,
    unlink: Vec<String>,
    create: Vec<String>,
    change: Vec<String>,
    after: Vec<String>,
    links: Vec<String>,
    triggers: Vec<String>,
    /// Would lose rows or values, so they are written as comments.
    lose: Vec<String>,
}

/// One foreign key, with the names of the target.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Key<'a> {
    parent: &'a str,
    columns: Vec<(String, String)>,
}

/// `read` counts the tables whose definition is read.
pub async fn script(sides: &[Side; 2], read: &AtomicU64) -> Result<String, DbError> {
    let [source, target] = sides;
    let (from, to) = (source.kind, target.kind);
    let names = sides
        .each_ref()
        .map(|side| Names::new(&side.schema, side.kind, from, to));
    let same = from == to || from.is_sqlite() && to.is_sqlite();
    // The definitions of Oracle name the schema that they come from.
    let rehome = |sql: String| match (from, &names[0].home, &names[1].home) {
        (DriverKind::Oracle, Some(here), there) if same => {
            let there = there.as_ref().map(|there| format!("{}.", to.quote(there)));
            sql.replace(&format!("{}.", from.quote(here)), &there.unwrap_or_default())
        }
        _ => sql,
    };
    let rehomed = |list: Vec<String>| list.into_iter().map(rehome).collect::<Vec<_>>();
    let left = index(&source.schema, &names[0]);
    let right = index(&target.schema, &names[1]);
    let keys = [
        keys(&source.schema, &names[0], &left),
        keys(&target.schema, &names[1], &right),
    ];
    let structure = |side: &'static str, engine: EngineHandle, table: TableRef| async move {
        let found = sync::structure(&engine, &table).await;
        read.fetch_add(1, Ordering::Relaxed);
        found.map_err(|error| match error {
            DbError::NotConnected => error,
            _ => DbError::InvalidConfig(format!("{} of the {side}: {error}", table.display_name())),
        })
    };
    let from_source =
        |table: &Table| structure("baseline", source.engine.clone(), table.entity.table.clone());
    let from_target = |table: &Table| structure("target", target.engine.clone(), table.entity.table.clone());

    let mut out = Script::default();
    let missing: Vec<_> = left.iter().filter(|(key, _)| !right.contains_key(*key)).collect();
    // A new table by its key, with the name that it gets.
    let mut created: BTreeMap<&str, TableRef> = BTreeMap::new();
    if same {
        let place = |key: &str| missing.iter().position(|(own, _)| own.as_str() == key);
        let needs: Vec<Vec<usize>> = missing
            .iter()
            .map(|(key, _)| {
                let own = keys[0].get(key.as_str()).into_iter().flatten();
                own.filter_map(|(link, _)| place(link.parent)).collect()
            })
            .collect();
        for (key, table) in backup::in_order(missing.clone(), &needs) {
            let mut name = table.entity.table.clone();
            if from == DriverKind::Oracle && name.schema == names[0].home {
                name.schema = names[1].home.clone();
            }
            created.insert(key, name.clone());
            let parts = from_source(table).await?.parts;
            if parts.create.is_empty() {
                out.notes.push(format!(
                    "{} is not here, because another table creates it.",
                    table.name
                ));
                continue;
            }
            out.before
                .extend(backup::schemas(to, [(name.clone(), Default::default())].iter()));
            out.before.extend(shared(to, parts.before));
            out.create.push(rehome(parts.create));
            // The new table is empty: its numbers start again.
            let after = rehomed(parts.after).into_iter();
            out.after
                .extend(after.filter(|statement| !statement.starts_with("SELECT setval(")));
            out.links.extend(rehomed(parts.links));
            if to == DriverKind::Postgres && !parts.triggers.is_empty() {
                // They come with functions, which would replace those of the target.
                out.notes
                    .push(format!("The triggers of {} are not here.", table.name));
            } else {
                out.triggers.extend(rehomed(parts.triggers));
            }
        }
    } else {
        let mut groups: BTreeMap<Option<String>, Vec<usize>> = BTreeMap::new();
        for (key, table) in &missing {
            let own = table.entity.table.schema.clone();
            let into = match to {
                _ if own.is_none() || own == names[0].home => names[1].home.clone(),
                DriverKind::Postgres | DriverKind::DuckDb | DriverKind::SqlServer => own,
                _ => None,
            };
            let name = TableRef {
                schema: into.clone(),
                name: transfer::folded(&table.entity.table.name, from, to),
            };
            out.before
                .extend(backup::schemas(to, [(name.clone(), Default::default())].iter()));
            created.insert(key, name);
            groups.entry(into).or_default().push(table.at);
        }
        // The new tables can refer to a key that the script adds.
        let mut keyed = (*target.schema).clone();
        for (key, old) in &right {
            let Some(new) = left.get(key) else { continue };
            for info in &mut keyed.tables[old.at].columns {
                let field = new.fields.get(&names[1].name(&info.name));
                info.primary_key = field.is_some_and(|field| field.info.primary_key);
            }
        }
        for (into, chosen) in groups {
            let (source, target) = ((&*source.schema, from), (&keyed, to));
            let plan =
                transfer::plan(source, target, into.as_deref(), &chosen).map_err(DbError::InvalidConfig)?;
            let (create, links) = plan.statements();
            out.create.extend(create.into_iter().map(|sql| format!("{sql};")));
            out.links.extend(links.into_iter().map(|sql| format!("{sql};")));
            out.notes.extend(plan.notes);
        }
        if !missing.is_empty() {
            out.notes.push(
                "The new tables have no defaults, automatic numbers, checks, triggers or indexes of their own.".into(),
            );
        }
    }

    let none = BTreeMap::new();
    for (key, new) in &left {
        let Some(old) = right.get(key) else { continue };
        let own = |side: usize| keys[side].get(key.as_str()).unwrap_or(&none);
        let [wanted, there] = [own(0), own(1)];
        let changed = pairs(&new.fields, &old.fields).any(|(a, b)| {
            !a.zip(b)
                .is_some_and(|(a, b)| a.matches(b, from.is_sqlite() && to.is_sqlite()))
        });
        if !changed && wanted.keys().eq(there.keys()) {
            continue;
        }
        let now = from_target(old).await?;
        let definition = match same {
            true => {
                let mut found = from_source(new).await?;
                found.parts.create = rehome(found.parts.create);
                Some(found)
            }
            false => None,
        };
        let mut design = Design::modify(to, old.entity.table.clone(), &old.entity.columns, &now);
        let links: Vec<&Key> = wanted.keys().filter(|link| !there.contains_key(link)).collect();
        let mut work = Work {
            from,
            to,
            table: old,
            design: &mut design,
            definition: definition.as_ref(),
            out: &mut out,
        };
        work.columns(new);
        work.primary_key(new);
        let parent = |key: &str| match right.get(key) {
            Some(table) => Some((table.entity.table.clone(), Some(table))),
            None => Some((created.get(key)?.clone(), None)),
        };
        for link in links {
            let (columns, theirs): (Vec<_>, Vec<_>) = wanted[link].pairs.iter().cloned().unzip();
            let Some((parent, table)) = parent(link.parent) else {
                continue;
            };
            let named = |table: Option<&Table>, other: &Table, names: &[String]| -> Vec<String> {
                let name = |name: &String| match table.and_then(|table| table.fields.get(name)) {
                    Some(field) => field.info.name.clone(),
                    None => {
                        let field = other.fields.get(name);
                        transfer::folded(field.map_or(name, |field| &field.info.name), from, to)
                    }
                };
                names.iter().map(name).collect()
            };
            let own = named(Some(old), new, &columns);
            let theirs = named(table, &left[link.parent], &theirs);
            work.link(&own, &parent, &theirs, &wanted[link]);
        }
        for link in there.keys().filter(|link| !wanted.contains_key(link)) {
            work.unlink(&now, link, &right);
        }
        let statements = match design.statements() {
            Ok(statements) => statements,
            Err(why) => {
                out.notes.push(format!("{}: {why}", old.name));
                continue;
            }
        };
        if to == DriverKind::DuckDb && !statements.is_empty() {
            // DuckDB changes no table that has an index.
            for index in &now.indexes {
                let index = TableRef {
                    schema: old.entity.table.schema.clone(),
                    name: index.name.clone(),
                };
                out.first.push(format!("DROP INDEX {};", index.sql_name_for(to)));
            }
            out.after.extend(now.parts.after);
        }
        out.change
            .extend(statements.into_iter().map(|sql| format!("{sql};")));
    }

    let extra: Vec<_> = right.iter().filter(|(key, _)| !left.contains_key(*key)).collect();
    let needs: Vec<Vec<usize>> = extra
        .iter()
        .map(|(key, _)| {
            let place = |parent: &str| extra.iter().position(|(own, _)| own.as_str() == parent);
            let own = keys[1].get(key.as_str()).into_iter().flatten();
            own.filter_map(|(link, _)| place(link.parent)).collect()
        })
        .collect();
    // The tables that refer to others go before them.
    let drops = backup::in_order(extra, &needs).into_iter().rev();
    out.lose
        .extend(drops.map(|(_, table)| format!("DROP TABLE {};", table.entity.table.sql_name_for(to))));
    Ok(out.finish(to))
}

/// The foreign keys of each table, with the place of each one in the schema.
fn keys<'a>(
    schema: &Schema,
    names: &Names,
    tables: &'a BTreeMap<String, Table<'_>>,
) -> BTreeMap<&'a str, BTreeMap<Key<'a>, Origin>> {
    let places: HashMap<usize, &str> = tables
        .iter()
        .map(|(key, table)| (table.at, key.as_str()))
        .collect();
    let mut out: BTreeMap<&str, BTreeMap<Key, Origin>> = BTreeMap::new();
    for key in &schema.keys {
        let Some(first) = key.first() else { continue };
        let (Some(&child), Some(&parent)) = (places.get(&first.from.table), places.get(&first.to.table))
        else {
            continue;
        };
        let name = |end: crate::schema::Endpoint| &schema.tables[end.table].columns[end.column].name;
        let pair = |link: &Link| (names.name(name(link.from)), names.name(name(link.to)));
        let mut columns: Vec<_> = key.iter().map(pair).collect();
        columns.sort();
        let origin = Origin {
            columns: key.iter().map(|link| name(link.from).clone()).collect(),
            pairs: key.iter().map(pair).collect(),
        };
        out.entry(child)
            .or_default()
            .insert(Key { parent, columns }, origin);
    }
    out
}

/// How the constraint writes a key.
struct Origin {
    columns: Vec<String>,
    /// [`Key::columns`] in their own order, which must be that of an index.
    pairs: Vec<(String, String)>,
}

/// The constraint of `structure` that covers `columns`, in any order.
fn constraint<'a>(structure: &'a Structure, columns: &[String], parent: &str) -> Option<&'a structure::Item> {
    let wanted: BTreeSet<_> = columns.iter().map(String::as_str).collect();
    structure.keys.iter().find(|item| {
        let detail = item.detail.replace(['"', '`', '[', ']'], "");
        let Some((own, rest)) = detail
            .strip_prefix("FOREIGN KEY (")
            .and_then(|rest| rest.split_once(") REFERENCES "))
        else {
            return false;
        };
        let table = rest.split('(').next().unwrap_or_default().trim();
        let table = table.rsplit('.').next().unwrap_or(table);
        own.split(',').map(str::trim).collect::<BTreeSet<_>>() == wanted
            && table.eq_ignore_ascii_case(parent.rsplit('.').next().unwrap_or(parent))
    })
}

/// One table of the target that has to change.
struct Work<'a> {
    from: DriverKind,
    to: DriverKind,
    table: &'a Table<'a>,
    design: &'a mut Design,
    /// The table in the source, when both engines write it alike.
    definition: Option<&'a Structure>,
    out: &'a mut Script,
}

impl Work<'_> {
    fn note(&mut self, column: &str, why: &str) {
        self.out
            .notes
            .push(format!("{}.{column}: {why}", self.table.name));
    }

    fn columns(&mut self, new: &Table) {
        let to = self.to;
        let mut added = Vec::new();
        for (new, old) in pairs(&new.fields, &self.table.fields) {
            match (new, old) {
                (Some(new), Some(old)) => self.change(new, old),
                (Some(new), None) => added.push(new),
                (None, Some(old)) => {
                    let table = self.table.entity.table.sql_name_for(to);
                    let name = to.quote(&old.info.name);
                    self.out
                        .lose
                        .push(format!("ALTER TABLE {table} DROP COLUMN {name};"));
                }
                (None, None) => {}
            }
        }
        // In the order of the table, and those that others are worked out from first.
        let place = |field: &Field| {
            let mut columns = new.entity.columns.iter();
            columns.position(|column| column.name == field.info.name)
        };
        added.sort_by_key(|field| (self.is_computed(&field.info.name), place(field)));
        for field in added {
            self.add(field);
        }
    }

    /// Does the server work out the values in the source?
    fn is_computed(&self, column: &String) -> bool {
        self.definition
            .is_some_and(|source| source.parts.computed.contains(column))
    }

    /// The type that the column needs in the target, and the rest of its definition.
    fn wanted(&self, field: &Field) -> (String, String) {
        let info = field.info;
        if let Some(source) = self.definition {
            return design::definition(self.from, &source.parts.create, &info.name)
                .unwrap_or((info.data_type.clone(), String::new()));
        }
        let key = info.primary_key || !field.references.is_empty();
        let name = Type::of(self.from, &info.data_type).sql(self.to, key);
        match self.to {
            DriverKind::ClickHouse if info.nullable && !info.primary_key => {
                (format!("Nullable({name})"), String::new())
            }
            _ => (name.into_owned(), String::new()),
        }
    }

    fn change(&mut self, new: &Field, old: &Field) {
        let (to, info) = (self.to, old.info);
        let (data_type, _) = self.wanted(new);
        let data_type = plain(to, &data_type).to_owned();
        let retyped = match self.definition {
            _ if self.from.is_sqlite() && to.is_sqlite() => {
                !new.info.data_type.eq_ignore_ascii_case(&info.data_type)
            }
            _ if self.from == to => new.info.data_type != info.data_type,
            _ => match (Type::of(to, &info.data_type), Type::of(to, &data_type)) {
                (Type::Text(Some(length)), Type::Text(None)) => {
                    let why = format!("it takes up to {length} characters, and the baseline has no limit.");
                    self.note(&info.name, &why);
                    false
                }
                (there, wanted) => !holds(there, wanted),
            },
        };
        // ClickHouse has it in the type.
        let renulled = new.info.nullable != info.nullable && !new.info.primary_key;
        let retyped = retyped || renulled && to == DriverKind::ClickHouse;
        if !retyped && !renulled {
            return;
        }
        if self.is_computed(&new.info.name) {
            return self.note(
                &info.name,
                "the server works out its values, so change it by hand.",
            );
        }
        if to.is_sqlite() {
            let null = if new.info.nullable { "" } else { " NOT NULL" };
            let why = format!("it should be {data_type}{null}. {to} changes no column without a new table.");
            return self.note(&info.name, &why);
        }
        if retyped && !holds(Type::of(to, &data_type), Type::of(to, &info.data_type)) {
            let why = format!(
                "values can be cut or refused, from {} to {data_type}.",
                info.data_type
            );
            self.note(&info.name, &why);
        }
        let mut columns = self.design.columns.iter_mut();
        if let Some(column) = columns.find(|column| column.name == info.name) {
            if retyped {
                column.data_type = data_type;
            }
            column.nullable = new.info.nullable;
        }
    }

    fn add(&mut self, new: &Field) {
        let to = self.to;
        let name = match self.definition {
            Some(_) => new.info.name.clone(),
            None => transfer::folded(&new.info.name, self.from, to),
        };
        let (data_type, rest) = self.wanted(new);
        let (rest, unique) = without_keys(&rest);
        let computed = self.is_computed(&new.info.name);
        let mut nullable = new.info.nullable && !new.info.primary_key || computed;
        let upper = rest.to_ascii_uppercase();
        let filled = ["DEFAULT", "IDENTITY", "AUTO_INCREMENT"]
            .iter()
            .any(|word| upper.contains(word))
            || data_type.to_ascii_lowercase().ends_with("serial")
            || to == DriverKind::ClickHouse;
        if !nullable && !filled {
            if to.is_sqlite() {
                nullable = true;
                self.note(
                    &name,
                    "it is added without NOT NULL, which needs a default value.",
                );
            } else {
                self.note(
                    &name,
                    "it takes no NULL, so give it a DEFAULT if the table has rows.",
                );
            }
        }
        if unique {
            self.note(&name, "its UNIQUE is not here.");
        }
        self.design.columns.push(Column {
            name,
            data_type: format!("{data_type} {rest}").trim().to_owned(),
            nullable,
            ..Column::default()
        });
        if let (Some(source), DriverKind::Postgres | DriverKind::DuckDb) = (self.definition, to) {
            let before = shared(to, source.parts.before.clone());
            self.out.before.extend(before);
            let always = format!("ALTER COLUMN {} SET GENERATED ALWAYS;", to.quote(&new.info.name));
            let after = source.parts.after.iter();
            self.out
                .after
                .extend(after.filter(|statement| statement.ends_with(&always)).cloned());
        }
    }

    fn primary_key(&mut self, new: &Table) {
        if [self.from, self.to].contains(&DriverKind::ClickHouse) {
            return;
        }
        let key = |table: &Table| -> BTreeSet<String> {
            let fields = table.fields.iter().filter(|(_, field)| field.info.primary_key);
            fields.map(|(name, _)| name.clone()).collect()
        };
        let (wanted, there) = (key(new), key(self.table));
        if wanted == there {
            return;
        }
        if self.to.is_sqlite() || !there.is_empty() && !self.design.can_drop_keys() {
            let why = format!(
                "{}: its primary key should be {}. {} changes no key without a new table.",
                self.table.name,
                structure::list(&wanted.into_iter().collect::<Vec<_>>()),
                self.to
            );
            return self.out.notes.push(why);
        }
        self.design.drop_primary_key();
        for name in wanted {
            let field = match self.table.fields.get(&name) {
                Some(field) => field.info.name.clone(),
                None if self.definition.is_some() => new.fields[&name].info.name.clone(),
                None => transfer::folded(&new.fields[&name].info.name, self.from, self.to),
            };
            let mut columns = self.design.columns.iter_mut();
            if let Some(column) = columns.find(|column| column.name == field) {
                column.primary_key = true;
            }
        }
    }

    fn link(&mut self, own: &[String], parent: &TableRef, theirs: &[String], origin: &Origin) {
        let to = self.to;
        if to == DriverKind::ClickHouse {
            return;
        }
        if to.is_sqlite() || to == DriverKind::DuckDb {
            if let ([own], [key], true) = (own, theirs, to.is_sqlite()) {
                let mut columns = self.design.columns.iter_mut();
                let column = columns.find(|column| column.original.is_none() && column.name == *own);
                if let Some(column) = column {
                    // Unless its own definition already says so.
                    if !column.data_type.to_ascii_uppercase().contains("REFERENCES") {
                        column.references = Some((parent.clone(), key.clone()));
                    }
                    return;
                }
            }
            let why = format!("its foreign key to {} needs a new table.", parent.display_name());
            return self.note(&own.join(", "), &why);
        }
        let quoted = |names: &[String]| -> Vec<String> { names.iter().map(|name| to.quote(name)).collect() };
        let parent_name = parent.sql_name_for(to);
        let mut link = structure::foreign_key(
            &quoted(own),
            &parent_name,
            &quoted(theirs),
            "NO ACTION",
            "NO ACTION",
        );
        // What it does on delete, for example.
        let found = self
            .definition
            .and_then(|source| constraint(source, &origin.columns, &parent.name));
        if let Some((_, rules)) = found.and_then(|item| item.detail.rsplit_once(')')) {
            link.push_str(rules);
        }
        let table = self.table.entity.table.sql_name_for(to);
        self.out.links.push(format!("ALTER TABLE {table} ADD {link};"));
    }

    fn unlink(&mut self, now: &Structure, link: &Key, tables: &BTreeMap<String, Table>) {
        let to = self.to;
        let name = |key: &String| {
            self.table
                .fields
                .get(key)
                .map_or(key, |field| &field.info.name)
                .clone()
        };
        let columns: Vec<_> = link.columns.iter().map(|(own, _)| name(own)).collect();
        let parent = tables
            .get(link.parent)
            .map_or(link.parent, |table| &table.entity.table.name);
        match constraint(now, &columns, parent) {
            Some(item) if self.design.can_drop_keys() => {
                let what = match to {
                    DriverKind::MySql => "FOREIGN KEY",
                    _ => "CONSTRAINT",
                };
                let table = self.table.entity.table.sql_name_for(to);
                let name = to.quote(&item.name);
                self.out
                    .unlink
                    .push(format!("ALTER TABLE {table} DROP {what} {name};"));
            }
            _ => self.note(
                &columns.join(", "),
                &format!("its foreign key to {parent} should go, by hand."),
            ),
        }
    }
}

impl Script {
    fn finish(mut self, kind: DriverKind) -> String {
        let one_line = |text: &str| text.replace(['\n', '\r'], " ");
        let mut out = String::from("-- Gives this database the tables and columns of the baseline.\n");
        if !self.notes.is_empty() {
            out.push_str("--\n-- To check or do by hand:\n");
            for note in &self.notes {
                out.push_str(&format!("-- * {}\n", one_line(note)));
            }
        }
        let mut seen = BTreeSet::new();
        self.before.retain(|statement| seen.insert(statement.clone()));
        let sections = [
            ("Schemas, types and sequences", &self.before),
            ("Foreign keys that go", &self.unlink),
            ("New tables", &self.create),
            ("Changed tables", &self.change),
            ("Indexes", &self.after),
            ("Foreign keys", &self.links),
            ("Triggers", &self.triggers),
        ];
        let runs = sections.iter().any(|(_, statements)| !statements.is_empty());
        if !runs {
            out.push_str("\n-- There is nothing to run.\n");
        }
        if !self.first.is_empty() {
            out.push_str(&format!(
                "\n-- DuckDB changes no table with an index: they come back below.\n{}\n",
                self.first.join("\n")
            ));
        }
        // The others keep each change to a table as they make it.
        let whole = !matches!(
            kind,
            DriverKind::MySql | DriverKind::Oracle | DriverKind::ClickHouse
        );
        if runs && whole {
            out.push_str(&format!("\n{}", sync::start(kind)));
        }
        for (title, statements) in sections {
            if !statements.is_empty() {
                out.push_str(&format!("\n-- {title}\n{}\n", statements.join("\n")));
            }
        }
        if !self.lose.is_empty() {
            out.push_str(
                "\n-- Only the target has these. Remove the dashes to delete them with their data.\n\
                 -- A table or column with a new name is here too, under its old one.\n",
            );
            for statement in &self.lose {
                out.push_str(&format!("-- {}\n", one_line(statement)));
            }
        }
        if runs && whole {
            out.push_str(sync::end(kind));
        }
        out
    }
}

/// Does a column of type `there` take every value of `wanted`?
fn holds(there: Type, wanted: Type) -> bool {
    match (there, wanted) {
        (Type::Int(there), Type::Int(wanted)) => there >= wanted,
        (Type::Decimal(None), Type::Int(_) | Type::Decimal(_)) => true,
        (Type::Decimal(Some((digits, scale))), Type::Int(bits)) => {
            let needed = match bits {
                16 => 5,
                32 => 10,
                _ => 19,
            };
            digits >= scale + needed
        }
        (Type::Decimal(Some((digits, scale))), Type::Decimal(Some((all, decimals)))) => {
            scale >= decimals && digits - scale >= all - decimals
        }
        (Type::Text(None), Type::Text(_)) | (Type::Double, Type::Real) => true,
        (Type::Text(Some(there)), Type::Text(Some(wanted))) => there >= wanted,
        _ => there == wanted,
    }
}

/// `serial` is only a way to create a column.
fn plain(kind: DriverKind, data_type: &str) -> &str {
    match (kind, data_type) {
        (DriverKind::Postgres, "smallserial") => "smallint",
        (DriverKind::Postgres, "serial") => "integer",
        (DriverKind::Postgres, "bigserial") => "bigint",
        _ => data_type,
    }
}

/// Types and sequences that other tables of the target can already have.
// shortcut: one with the same name and other values stays as it is, compare them when schemas list types.
fn shared(kind: DriverKind, statements: Vec<String>) -> Vec<String> {
    let guarded = |statement: String| {
        match kind {
        DriverKind::Postgres => format!(
            "DO $castordb$ BEGIN\n    {statement}\nEXCEPTION WHEN duplicate_object THEN NULL;\nEND $castordb$;"
        ),
        _ => statement.replacen("CREATE SEQUENCE ", "CREATE SEQUENCE IF NOT EXISTS ", 1),
    }
    };
    statements.into_iter().map(guarded).collect()
}

/// The rest of a definition without what a new column says apart, and whether it was UNIQUE.
fn without_keys(rest: &str) -> (String, bool) {
    let words = design::words(rest);
    let is = |at: usize, word: &str| words.get(at).is_some_and(|w| w.eq_ignore_ascii_case(word));
    let (mut out, mut unique, mut at) = (Vec::new(), false, 0);
    while at < words.len() {
        let skip = if is(at, "NOT") && is(at + 1, "NULL") {
            2
        } else if is(at, "NULL") && !(at > 0 && (is(at - 1, "DEFAULT") || is(at - 1, "SET"))) {
            1
        } else if is(at, "PRIMARY") && is(at + 1, "KEY") {
            2 + usize::from(is(at + 2, "AUTOINCREMENT"))
        } else if is(at, "UNIQUE") {
            unique = true;
            1
        } else {
            out.push(words[at]);
            at += 1;
            continue;
        };
        at += skip;
    }
    (out.join(" "), unique)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wider_type_is_left_as_it_is() {
        for (there, wanted, fits) in [
            (Type::Int(64), Type::Int(32), true),
            (Type::Int(32), Type::Int(64), false),
            (Type::Decimal(Some((38, 0))), Type::Int(64), true),
            (Type::Decimal(Some((10, 2))), Type::Int(32), false),
            (Type::Decimal(Some((12, 2))), Type::Decimal(Some((10, 2))), true),
            (Type::Decimal(Some((12, 2))), Type::Decimal(Some((12, 4))), false),
            (Type::Decimal(Some((12, 2))), Type::Decimal(None), false),
            (Type::Text(None), Type::Text(Some(9)), true),
            (Type::Text(Some(9)), Type::Text(None), false),
            (Type::Real, Type::Double, false),
            (Type::Date, Type::DateTime, false),
        ] {
            assert_eq!(holds(there, wanted), fits, "{there:?} {wanted:?}");
        }
    }

    #[test]
    fn a_new_column_keeps_its_definition_without_the_keys() {
        for (rest, kept, unique) in [
            ("DEFAULT NULL NULL", "DEFAULT NULL", false),
            ("NOT NULL DEFAULT 'NOT NULL'", "DEFAULT 'NOT NULL'", false),
            ("PRIMARY KEY AUTOINCREMENT", "", false),
            (
                "UNIQUE REFERENCES p (id) ON DELETE SET NULL",
                "REFERENCES p (id) ON DELETE SET NULL",
                true,
            ),
        ] {
            assert_eq!(without_keys(rest), (kept.to_owned(), unique), "{rest}");
        }
    }
}
