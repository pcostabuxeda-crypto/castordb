//! Comparing workspaces never changes their active tabs or result cursors.
use super::{run_io, Action, ConnectionState, Desktop, Id, QueryId, Request, Task};
use castordb_core::schema::{
    compare::{compare, Difference, Kind},
    Schema,
};
use castordb_core::DriverKind;
use std::fmt;
use std::sync::Arc;

#[cfg(test)]
mod tests;
mod view;

type Report = Arc<[Difference]>;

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
    Export,
    Saved(QueryId, Result<Option<String>, String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Source {
    id: Id,
    label: String,
    kind: DriverKind,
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
                self.request_comparison(pair);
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
            Command::Export if !c.saving => {
                if let State::Ready(report) = &c.state {
                    let request = c.request;
                    c.saving = true;
                    c.notice = None;
                    return Task::perform(save(c.pair.clone(), report.clone()), move |result| {
                        Action::Compare(Command::Saved(request, result))
                    });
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
        let [left, right] = self.pair.each_ref().map(|s| s.kind);
        let token = self.request;
        self.state = State::Computing;
        Some(Task::perform(
            run_io(move || Ok(Arc::from(compare((&a, left), (&b, right))))),
            move |result| Action::Compare(Command::Computed(token, result)),
        ))
    }
}

fn label(kind: Kind) -> &'static str {
    match kind {
        Kind::Added => "Added",
        Kind::Removed => "Removed",
        Kind::Changed => "Changed",
    }
}

fn write_report(
    writer: impl std::io::Write,
    pair: &[Source; 2],
    report: &[Difference],
) -> std::io::Result<()> {
    use serde_json::json;
    let source = |s: &Source| {
        // Keep the PostgreSQL account and server address out of shared reports.
        let database = match s.kind {
            DriverKind::Postgres | DriverKind::MySql | DriverKind::SqlServer => {
                s.label.rsplit_once('/').map(|(_, database)| database)
            }
            DriverKind::Sqlite | DriverKind::DuckDb => Some(s.label.as_str()),
        };
        json!({"workspace":s.id,"database":database,"engine":s.kind.to_string()})
    };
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

async fn save(pair: [Source; 2], report: Report) -> Result<Option<String>, String> {
    let Some(file) = rfd::AsyncFileDialog::new()
        .set_title("Export all schema differences")
        .set_file_name("schema-comparison.json")
        .add_filter("JSON", &["json"])
        .save_file()
        .await
    else {
        return Ok(None);
    };
    let path = file.path().to_owned();
    run_io(move || {
        use std::io::Write;
        let mut out = std::io::BufWriter::new(std::fs::File::create(&path)?);
        write_report(&mut out, &pair, &report)?;
        out.flush()?;
        Ok(Some(path.display().to_string()))
    })
    .await
}
