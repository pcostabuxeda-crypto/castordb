//! Comparing workspaces never changes their active tabs or result cursors.
use super::{run_io, Action, ConnectionState, Desktop, Id, QueryId, Request, Task};
use crate::grid::markdown_text;
use castordb_core::schema::{
    compare::{
        compare,
        script::{self, Side},
        summarize, Counts, Difference, Kind,
    },
    Schema,
};
use castordb_core::DriverKind;
use std::fmt;
use std::io::{self, Write};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

pub mod copy;
pub mod data;
#[cfg(test)]
mod tests;
mod view;

type Report = Arc<[Difference]>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Export {
    Json,
    Markdown,
    /// Markdown with only the differences that match the filters.
    Filtered,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Schemas,
    Rows,
    Copy,
}

#[derive(Debug, Clone)]
pub enum Command {
    Open,
    Close,
    Select(usize, Id),
    Swap,
    Refresh,
    Computed(QueryId, Result<Report, String>),
    Filter(Option<Kind>),
    Search(String),
    More,
    /// Writes the SQL that gives the target the tables of the baseline.
    Script,
    StopScript,
    /// With the request and the run that it answers.
    Written((QueryId, u64), Result<String, String>),
    Export(Export),
    Saved(QueryId, Result<Option<String>, String>),
    Show(Tab),
    Data(data::Event),
    Copy(copy::Event),
}

impl Command {
    pub fn tick() -> Self {
        Self::Data(data::Event::Tick)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Source {
    id: Id,
    label: String,
    kind: DriverKind,
    read_only: bool,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}   {}   ·   {}", self.id, self.label, self.kind)
    }
}

enum State {
    Loading([Option<Arc<Schema>>; 2]),
    Computing,
    Ready(Report),
    Failed(String),
}

pub(super) struct Comparison {
    pair: [Source; 2],
    request: QueryId,
    state: State,
    schemas: Option<[Arc<Schema>; 2]>,
    tab: Tab,
    data: data::Data,
    copy: copy::Copy,
    script: data::Script,
    script_run: u64,
    search: String,
    filter: Option<Kind>,
    limit: usize,
    saving: bool,
    notice: Option<String>,
}

const PAGE: usize = 100;

impl Desktop {
    pub(super) fn sources(&self) -> Vec<Source> {
        self.workspaces
            .iter()
            .filter_map(|workspace| {
                let ConnectionState::Connected { label, kind } = &workspace.app.connection else {
                    return None;
                };
                Some(Source {
                    id: workspace.id,
                    label: label.clone(),
                    kind: *kind,
                    read_only: workspace.app.safety.read_only,
                })
            })
            .collect()
    }

    fn request_comparison(&mut self, pair: [Source; 2]) {
        let request = self.active_app().next_query_id;
        self.active_app().next_query_id += 2;
        let mut comparison = Comparison::new(pair, request);
        for (i, source) in comparison.pair.iter().enumerate() {
            let engine = self
                .workspaces
                .iter()
                .find(|w| w.id == source.id)
                .and_then(|w| w.app.engine.as_ref());
            if !engine.is_some_and(|handle| {
                handle
                    .send(Request::LoadSchema {
                        id: request + i as u64,
                    })
                    .is_ok()
            }) {
                comparison.state =
                    State::Failed(format!("Cannot reach {}. Reconnect and try again.", source.label));
                break;
            }
        }
        self.comparison = Some(comparison);
    }

    /// Closes the comparison and shows the script in the workspace that it is for.
    fn open_script(&mut self, target: Id, title: String, script: &str) -> Task<Action> {
        let Some(index) = self.workspaces.iter().position(|w| w.id == target) else {
            return Task::none();
        };
        self.comparison = None;
        let open = self.workspaces[index].app.open_script(title, script);
        let open = open.map(move |message| Action::Scoped(target, message));
        Task::batch([self.activate(index), open])
    }

    pub(super) fn compare(&mut self, command: Command) -> Task<Action> {
        if matches!(command, Command::Open) && self.comparison.is_none() && self.current().can_switch() {
            let mut sources = self.sources();
            if sources.len() >= 2 {
                let active = sources
                    .iter()
                    .position(|s| s.id == self.current().id)
                    .unwrap_or_default();
                let first = sources.remove(active);
                self.request_comparison([first, sources.remove(0)]);
            }
            return Task::none();
        }
        let Some(c) = &mut self.comparison else {
            return Task::none();
        };
        match command {
            // A copy belongs to these connections until it ends.
            Command::Close | Command::Swap | Command::Refresh | Command::Select(..)
                if c.copy.running().is_some() => {}
            Command::Copy(event) => return self.copy_action(event),
            Command::Show(tab) => {
                c.tab = tab;
                c.filter = None;
                c.limit = PAGE;
            }
            Command::Close => {
                self.comparison = None;
                return self.activate(self.active);
            }
            Command::Swap | Command::Refresh | Command::Select(..) => {
                let mut pair = c.pair.clone();
                match command {
                    Command::Swap => pair.swap(0, 1),
                    Command::Select(side, id) => {
                        let Some(source) = self.sources().into_iter().find(|s| s.id == id) else {
                            return Task::none();
                        };
                        if side > 1 || pair[side].id == id {
                            return Task::none();
                        }
                        if pair[1 - side].id == id {
                            pair.swap(0, 1);
                        } else {
                            pair[side] = source;
                        }
                    }
                    _ => {}
                }
                let refresh = matches!(command, Command::Refresh);
                let kept = self.comparison.take().map(|c| {
                    let swapped = pair[0] == c.pair[1] && pair[1] == c.pair[0];
                    let copy = if refresh {
                        c.copy.carry()
                    } else {
                        copy::Copy::default()
                    };
                    (c.tab, c.data.carry(swapped), copy)
                });
                self.request_comparison(pair);
                if let Some((c, kept)) = self.comparison.as_mut().zip(kept) {
                    (c.tab, c.data, c.copy) = kept;
                }
            }
            Command::Data(data::Event::Written(run, Ok(script))) if c.data.is_script(run) => {
                let (target, title) = (c.pair[1].id, c.data.script_title());
                return self.open_script(target, title, &script);
            }
            Command::Script if !c.running() && matches!(c.state, State::Ready(_)) => {
                let side = |(source, schema): (&Source, &Arc<Schema>)| {
                    let found = self.workspaces.iter().find(|w| w.id == source.id)?;
                    Some(Side {
                        engine: found.app.engine.clone()?,
                        kind: source.kind,
                        schema: schema.clone(),
                    })
                };
                let sides = c.schemas.as_ref().and_then(|[a, b]| {
                    let [from, to] = &c.pair;
                    Some([side((from, a))?, side((to, b))?])
                });
                let Some(sides) = sides else {
                    let error = "A connection was closed. Reconnect and try again.";
                    c.script = data::Script::Failed(error.into());
                    return Task::none();
                };
                c.script_run += 1;
                let run = (c.request, c.script_run);
                let read = Arc::<AtomicU64>::default();
                let counter = read.clone();
                let (task, handle) = Task::perform(
                    async move {
                        let script = script::script(&sides, &counter).await;
                        script.map_err(|error| error.to_string())
                    },
                    move |result| Action::Compare(Command::Written(run, result)),
                )
                .abortable();
                c.script = data::Script::Writing(read, handle.abort_on_drop());
                return task;
            }
            Command::StopScript => c.script = data::Script::None,
            Command::Written(run, result) if run == (c.request, c.script_run) && c.writing() => {
                match result {
                    Ok(script) => {
                        let target = c.pair[1].id;
                        return self.open_script(target, "Match baseline".into(), &script);
                    }
                    Err(error) => c.script = data::Script::Failed(error),
                }
            }
            Command::Data(event) => {
                let engine = |source: &Source| {
                    let found = self.workspaces.iter().find(|w| w.id == source.id)?;
                    Some((found.app.engine.clone()?, source.kind))
                };
                let sources = engine(&c.pair[0]).zip(engine(&c.pair[1])).map(<[_; 2]>::from);
                return c.data_action(event, sources);
            }
            Command::Computed(id, result) if id == c.request && matches!(c.state, State::Computing) => {
                c.state = match result {
                    Ok(report) => State::Ready(report),
                    Err(error) => State::Failed(error),
                };
            }
            Command::Search(text) => {
                c.search = text;
                c.limit = PAGE;
            }
            Command::Filter(filter) => {
                c.filter = filter;
                c.limit = PAGE;
            }
            Command::More => c.limit += PAGE,
            Command::Export(export) if !c.saving => {
                if let State::Ready(report) = &c.state {
                    let request = c.request;
                    let saved = move |result| Action::Compare(Command::Saved(request, result));
                    let task = if export == Export::Json {
                        let (pair, report) = (c.pair.clone(), report.clone());
                        Task::perform(save(export, move |out| write_report(out, &pair, &report)), saved)
                    } else {
                        let text = c.markdown(report, export == Export::Filtered);
                        Task::perform(save(export, move |out| out.write_all(text.as_bytes())), saved)
                    };
                    c.saving = true;
                    c.notice = None;
                    return task;
                }
            }
            Command::Saved(id, result) if id == c.request => {
                c.saving = false;
                c.notice = match result {
                    Ok(Some(name)) => Some(format!("Saved {name}")),
                    Ok(None) => None,
                    Err(error) => Some(format!("Export failed. {error}")),
                };
            }
            _ => {}
        }
        Task::none()
    }
}

impl Comparison {
    fn new(pair: [Source; 2], request: QueryId) -> Self {
        Self {
            pair,
            request,
            state: State::Loading([None, None]),
            schemas: None,
            tab: Tab::default(),
            data: data::Data::default(),
            copy: copy::Copy::default(),
            script: data::Script::default(),
            script_run: 0,
            search: String::new(),
            filter: None,
            limit: PAGE,
            saving: false,
            notice: None,
        }
    }

    pub(super) fn includes(&self, id: Id) -> bool {
        self.pair.iter().any(|source| source.id == id)
    }

    /// The workspace and the request number must both match. A previous refresh
    /// or diagram can finish after the user has already chosen a different pair.
    pub(super) fn receive(
        &mut self,
        id: Id,
        request: QueryId,
        result: Result<Arc<Schema>, String>,
    ) -> Option<Task<Action>> {
        let side = self.pair.iter().position(|s| s.id == id)?;
        if self.request + side as u64 != request {
            return None;
        }
        let State::Loading(snapshots) = &mut self.state else {
            return Some(Task::none());
        };
        match result {
            Err(error) => {
                self.state = State::Failed(format!("{} — {error}", self.pair[side].label));
                return Some(Task::none());
            }
            Ok(schema) => snapshots[side] = Some(schema),
        }
        let [Some(a), Some(b)] = snapshots else {
            return Some(Task::none());
        };
        let (a, b) = (a.clone(), b.clone());
        let schemas = [a.clone(), b.clone()];
        self.data.match_columns(&schemas);
        let user = self.pair[1].label.split('@').next().unwrap_or_default();
        self.copy
            .load(&schemas, self.pair.each_ref().map(|s| s.kind), user);
        self.schemas = Some(schemas);
        let [left, right] = self.pair.each_ref().map(|s| s.kind);
        let token = self.request;
        self.state = State::Computing;
        Some(Task::perform(
            run_io(move || Ok(Arc::from(compare((&a, left), (&b, right))))),
            move |result| Action::Compare(Command::Computed(token, result)),
        ))
    }

    /// Something is being read, so the count on screen moves.
    pub(super) fn running(&self) -> bool {
        self.data.running() || self.writing()
    }

    fn writing(&self) -> bool {
        matches!(self.script, data::Script::Writing(..))
    }

    fn is_filtered(&self) -> bool {
        self.filter.is_some() || !self.search.trim().is_empty()
    }

    /// `filtered` keeps only the differences that match the filters, on every page.
    fn markdown(&self, report: &[Difference], filtered: bool) -> String {
        let included: Vec<_> = if filtered {
            self.matches(report).collect()
        } else {
            report.iter().collect()
        };
        let source = |s: &Source| {
            let name = database(s).map_or("Unknown database".into(), markdown_text);
            format!("{name} ({}, workspace {})", s.kind, s.id)
        };
        let mut scope = if filtered {
            format!("{} of {} differences", included.len(), report.len())
        } else {
            format!("all differences ({})", report.len())
        };
        if filtered {
            if let Some(kind) = self.filter {
                scope.push_str(&format!(", change: {}", label(kind)));
            }
            if !self.search.trim().is_empty() {
                scope.push_str(&format!(", search: {}", markdown_text(self.search.trim())));
            }
        }
        let summary = summarize(included.iter().copied());
        let counts = |c: Counts| format!("{} | {} | {}", c.added, c.removed, c.changed);
        let mut out = format!(
            "# Schema comparison\n\n\
             - **Baseline:** {}\n\
             - **Target:** {}\n\
             - **Included:** {scope}\n\n\
             ## Summary\n\n\
             | | Added | Removed | Changed |\n\
             | --- | ---: | ---: | ---: |\n\
             | Tables | {} |\n\
             | Columns | {} |\n\n\
             A changed table has column differences. Columns inside added or removed tables are not counted.\n\n\
             ## Differences\n\n",
            source(&self.pair[0]),
            source(&self.pair[1]),
            counts(summary.tables),
            counts(summary.columns),
        );
        if included.is_empty() {
            out.push_str("No differences.\n");
            return out;
        }
        out.push_str("| Change | Table | Column | Baseline | Target |\n| --- | --- | --- | --- | --- |\n");
        let cell =
            |value: &Option<String>, missing: &str| value.as_deref().map_or(missing.into(), markdown_text);
        for d in included {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} |\n",
                label(d.kind()),
                markdown_text(&d.table),
                cell(&d.column, "*Entire table*"),
                cell(&d.before, "—"),
                cell(&d.after, "—"),
            ));
        }
        out
    }
}

fn label(kind: Kind) -> &'static str {
    match kind {
        Kind::Added => "Added",
        Kind::Removed => "Removed",
        Kind::Changed => "Changed",
    }
}

/// Keeps the account and server address out of shared reports.
fn database(s: &Source) -> Option<&str> {
    match s.kind {
        DriverKind::Postgres
        | DriverKind::MySql
        | DriverKind::SqlServer
        | DriverKind::ClickHouse
        | DriverKind::Oracle => s.label.rsplit_once('/').map(|(_, database)| database),
        DriverKind::Sqlite | DriverKind::DuckDb | DriverKind::LibSql => Some(s.label.as_str()),
    }
}

fn write_report(writer: impl Write, pair: &[Source; 2], report: &[Difference]) -> io::Result<()> {
    use serde_json::json;
    let source = |s: &Source| json!({"workspace":s.id,"database":database(s),"engine":s.kind.to_string()});
    let differences = report
        .iter()
        .map(|d| {
            json!({
                "change":label(d.kind()), "table":d.table, "column":d.column,
                "before":d.before, "after":d.after
            })
        })
        .collect::<Vec<_>>();
    serde_json::to_writer_pretty(
        writer,
        &json!({
            "baseline":source(&pair[0]),"target":source(&pair[1]),"differences":differences
        }),
    )?;
    Ok(())
}

async fn save(
    export: Export,
    write: impl FnOnce(&mut dyn Write) -> io::Result<()> + Send + 'static,
) -> Result<Option<String>, String> {
    let (title, name, format, extension) = match export {
        Export::Json => (
            "Export all schema differences",
            "schema-comparison.json",
            "JSON",
            "json",
        ),
        Export::Markdown => (
            "Export all schema differences",
            "schema-comparison.md",
            "Markdown",
            "md",
        ),
        Export::Filtered => (
            "Export filtered schema differences",
            "schema-comparison-filtered.md",
            "Markdown",
            "md",
        ),
    };
    let Some(file) = rfd::AsyncFileDialog::new()
        .set_title(title)
        .set_file_name(name)
        .add_filter(format, &[extension])
        .save_file()
        .await
    else {
        return Ok(None);
    };
    let path = file.path().to_owned();
    run_io(move || {
        let mut out = io::BufWriter::new(std::fs::File::create(&path)?);
        write(&mut out)?;
        out.flush()?;
        Ok(Some(path.display().to_string()))
    })
    .await
}
