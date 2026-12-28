//! File import wizard: pick a CSV, Excel, JSON or Parquet file, check the preview and the detected types,
//! choose a new or an existing table and how columns map, confirm, then
//! follow the progress. The work itself runs in the core engine
//! (`Request::Import`), in one transaction.

use std::fmt;
use std::path::{Path, PathBuf};

use castordb_core::engine::QueryId;
use castordb_core::import::{
    ColumnType, Format, ImportColumn, ImportPlan, ImportProgress, Options, Preview, DELIMITERS, PREVIEW_ROWS,
};
use castordb_core::{ColumnInfo, DriverKind, TableKind, TableRef};
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::{
    button, checkbox, column, container, progress_bar, row, scrollable, space, text, text_input, Column, Row,
};
use iced::{Border, Center, Element, Fill, Font, Theme};

use crate::app::Message;
use crate::design::{self as ui, Icon};
use crate::sidebar::TableNode;

const CELL_WIDTH: f32 = 150.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Source,
    Destination,
    Review,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    NewTable,
    Existing,
}

/// A separator as offered in the pick list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Separator(pub u8);

impl fmt::Display for Separator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            b',' => "Comma  ,",
            b';' => "Semicolon  ;",
            b'\t' => "Tab",
            b'|' => "Pipe  |",
            _ => "Other",
        })
    }
}

/// A worksheet as offered in the pick list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sheet {
    pub index: usize,
    name: String,
}

impl fmt::Display for Sheet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

/// An existing table as offered in the pick list.
#[derive(Debug, Clone, PartialEq)]
pub struct TableChoice(pub TableRef);

impl fmt::Display for TableChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0.schema {
            Some(schema) => write!(f, "{schema}.{}", self.0.name),
            None => f.write_str(&self.0.name),
        }
    }
}

/// Which file column feeds a table column, as offered in the pick list.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub index: Option<usize>,
    label: String,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

#[derive(Debug, Clone)]
pub enum ImportAction {
    /// Toolbar button: choose a file.
    Open,
    Browse,
    FilePicked(Option<PathBuf>),
    /// A preview for request `generation`.
    Previewed(u64, Result<Preview, String>),
    Delimiter(Separator),
    Header(bool),
    Sheet(Sheet),
    Go(Step),
    Target(Target),
    NewName(String),
    Include(usize, bool),
    Rename(usize, String),
    Kind(usize, ColumnType),
    Table(TableChoice),
    Map(usize, Source),
    MapKind(usize, ColumnType),
    Start,
    Cancel,
    Close,
    OpenTable,
}

/// What the app must do after an [`ImportAction`].
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    None,
    PickFile,
    Preview {
        generation: u64,
        path: PathBuf,
        options: Option<Options>,
    },
    LoadColumns(TableRef),
    Start(ImportPlan),
    Cancel(QueryId),
    Close,
    OpenTable(TableRef),
}

/// A file column when creating a table.
#[derive(Debug, Clone)]
struct NewColumn {
    include: bool,
    name: String,
    kind: ColumnType,
}

/// A column of the existing table and what fills it.
#[derive(Debug, Clone)]
struct Mapping {
    column: ColumnInfo,
    source: Option<usize>,
    kind: ColumnType,
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Editing,
    Running {
        progress: Option<ImportProgress>,
        cancelling: bool,
    },
    Done {
        rows: u64,
    },
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
enum Columns {
    NotChosen,
    Loading,
    Loaded,
    Failed(String),
}

pub struct ImportWizard {
    id: QueryId,
    path: PathBuf,
    step: Step,
    generation: u64,
    preview: Option<Result<Preview, String>>,
    target: Target,
    new_name: String,
    new_columns: Vec<NewColumn>,
    table: Option<TableRef>,
    driver: Option<DriverKind>,
    columns: Columns,
    mappings: Vec<Mapping>,
    phase: Phase,
}

impl ImportWizard {
    /// A wizard for `path`; the returned effect loads its preview.
    pub fn new(id: QueryId, path: PathBuf) -> (Self, Effect) {
        let mut wizard = Self {
            id,
            path: PathBuf::new(),
            step: Step::Source,
            generation: 0,
            preview: None,
            target: Target::NewTable,
            new_name: String::new(),
            new_columns: Vec::new(),
            table: None,
            driver: None,
            columns: Columns::NotChosen,
            mappings: Vec::new(),
            phase: Phase::Editing,
        };
        let effect = wizard.set_file(path);
        (wizard, effect)
    }

    pub fn id(&self) -> QueryId {
        self.id
    }

    pub fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Running { .. })
    }

    /// Switches to another file (dropped or picked while open).
    pub fn set_file(&mut self, path: PathBuf) -> Effect {
        if self.is_running() {
            return Effect::None;
        }
        self.new_name = table_name_for(&path);
        self.path = path;
        self.step = Step::Source;
        self.phase = Phase::Editing;
        self.reload(None)
    }

    fn reload(&mut self, options: Option<Options>) -> Effect {
        self.generation += 1;
        self.preview = None;
        Effect::Preview {
            generation: self.generation,
            path: self.path.clone(),
            options,
        }
    }

    fn preview(&self) -> Option<&Preview> {
        self.preview.as_ref().and_then(|preview| preview.as_ref().ok())
    }

    pub fn update(&mut self, action: ImportAction) -> Effect {
        let editing = self.phase == Phase::Editing;
        match action {
            ImportAction::Open | ImportAction::Browse if !self.is_running() => return Effect::PickFile,
            ImportAction::FilePicked(Some(path)) => return self.set_file(path),
            ImportAction::Previewed(generation, result) if generation == self.generation => {
                if let Ok(preview) = &result {
                    self.new_columns = preview
                        .headers
                        .iter()
                        .zip(&preview.types)
                        .map(|(name, kind)| NewColumn {
                            include: true,
                            name: name.clone(),
                            kind: *kind,
                        })
                        .collect();
                }
                self.preview = Some(result);
                self.automap();
            }
            ImportAction::Delimiter(Separator(delimiter)) if editing => {
                let options = self.preview().map(|preview| preview.options).unwrap_or_default();
                return self.reload(Some(Options { delimiter, ..options }));
            }
            ImportAction::Header(header) if editing => {
                if let Some(options) = self.preview().map(|preview| preview.options) {
                    return self.reload(Some(Options {
                        has_header: header,
                        ..options
                    }));
                }
            }
            ImportAction::Sheet(sheet) if editing => {
                if let Some(options) = self.preview().map(|preview| preview.options) {
                    return self.reload(Some(Options {
                        sheet: sheet.index,
                        ..options
                    }));
                }
            }
            // After a failed or cancelled import the settings can be fixed
            // and run again; a finished one only closes.
            ImportAction::Go(step)
                if !self.is_running()
                    && !matches!(self.phase, Phase::Done { .. })
                    && self.can_visit(step) =>
            {
                self.phase = Phase::Editing;
                self.step = step;
            }
            ImportAction::Target(target) if editing => self.target = target,
            ImportAction::NewName(name) if editing => self.new_name = name,
            ImportAction::Include(index, include) if editing => {
                if let Some(column) = self.new_columns.get_mut(index) {
                    column.include = include;
                }
            }
            ImportAction::Rename(index, name) if editing => {
                if let Some(column) = self.new_columns.get_mut(index) {
                    column.name = name;
                }
            }
            ImportAction::Kind(index, kind) if editing => {
                if let Some(column) = self.new_columns.get_mut(index) {
                    column.kind = kind;
                }
            }
            ImportAction::Table(TableChoice(table)) if editing => {
                self.table = Some(table.clone());
                self.columns = Columns::Loading;
                self.mappings.clear();
                return Effect::LoadColumns(table);
            }
            ImportAction::Map(index, source) if editing => {
                let kind = source.index.and_then(|source| {
                    self.preview()
                        .and_then(|preview| preview.types.get(source).copied())
                });
                if let Some(mapping) = self.mappings.get_mut(index) {
                    mapping.source = source.index;
                    // Text from the file can go into any column; keep the
                    // column's own conversion unless the file has plain text.
                    if kind == Some(ColumnType::Text) {
                        mapping.kind = ColumnType::Text;
                    } else if source.index.is_some() {
                        mapping.kind = ColumnType::for_sql_type(self.driver, &mapping.column.data_type);
                    }
                }
            }
            ImportAction::MapKind(index, kind) if editing => {
                if let Some(mapping) = self.mappings.get_mut(index) {
                    mapping.kind = kind;
                }
            }
            ImportAction::Start if editing => {
                if let Ok(plan) = self.plan() {
                    self.phase = Phase::Running {
                        progress: None,
                        cancelling: false,
                    };
                    return Effect::Start(plan);
                }
            }
            ImportAction::Cancel => {
                if let Phase::Running { cancelling, .. } = &mut self.phase {
                    *cancelling = true;
                    return Effect::Cancel(self.id);
                }
            }
            ImportAction::Close if !self.is_running() => return Effect::Close,
            ImportAction::OpenTable => {
                if let (Phase::Done { .. }, Ok(plan)) = (&self.phase, self.plan()) {
                    return Effect::OpenTable(plan.table);
                }
            }
            // Out-of-date previews, a dismissed file dialog, and edits while
            // an import runs change nothing.
            _ => {}
        }
        Effect::None
    }

    /// Columns of the chosen existing table, once loaded.
    pub fn columns_loaded(
        &mut self,
        driver: Option<DriverKind>,
        table: &TableRef,
        columns: Result<&[ColumnInfo], &str>,
    ) {
        if self.table.as_ref() != Some(table) {
            return;
        }
        self.driver = driver;
        match columns {
            Ok(columns) => {
                self.mappings = columns
                    .iter()
                    .map(|column| Mapping {
                        column: column.clone(),
                        source: None,
                        kind: ColumnType::for_sql_type(driver, &column.data_type),
                    })
                    .collect();
                self.columns = Columns::Loaded;
                self.automap();
            }
            Err(error) => self.columns = Columns::Failed(error.to_owned()),
        }
    }

    /// Feeds each table column from the file column of the same name, if any.
    fn automap(&mut self) {
        let Some(headers) = self.preview().map(|preview| preview.headers.clone()) else {
            return;
        };
        let key = |name: &str| -> String {
            name.chars()
                .filter(char::is_ascii_alphanumeric)
                .collect::<String>()
                .to_ascii_lowercase()
        };
        for mapping in &mut self.mappings {
            mapping.source = headers
                .iter()
                .position(|header| key(header) == key(&mapping.column.name));
        }
    }

    pub fn on_progress(&mut self, progress: ImportProgress) {
        if let Phase::Running {
            progress: current, ..
        } = &mut self.phase
        {
            *current = Some(progress);
        }
    }

    pub fn on_finished(&mut self, rows: u64) {
        self.phase = Phase::Done { rows };
    }

    pub fn on_failed(&mut self, error: String) {
        self.phase = Phase::Failed(error);
    }

    pub fn on_cancelled(&mut self) {
        self.phase = Phase::Cancelled;
    }

    fn can_visit(&self, step: Step) -> bool {
        match step {
            Step::Source => true,
            Step::Destination => self.preview().is_some_and(|preview| !preview.headers.is_empty()),
            Step::Review => self.plan().is_ok(),
        }
    }

    /// The import as currently set up, or why it cannot run yet.
    fn plan(&self) -> Result<ImportPlan, String> {
        let preview = self.preview().ok_or("The file has not been read yet")?;
        let (table, create, columns) = match self.target {
            Target::NewTable => {
                let name = self.new_name.trim();
                if name.is_empty() {
                    return Err(String::from("Name the new table"));
                }
                let columns: Vec<ImportColumn> = self
                    .new_columns
                    .iter()
                    .enumerate()
                    .filter(|(_, column)| column.include)
                    .map(|(source, column)| ImportColumn {
                        source,
                        name: column.name.trim().to_owned(),
                        kind: column.kind,
                    })
                    .collect();
                if let Some(column) = columns.iter().find(|column| column.name.is_empty()) {
                    return Err(format!("Column {} needs a name", column.source + 1));
                }
                for (index, column) in columns.iter().enumerate() {
                    if columns[..index]
                        .iter()
                        .any(|other| other.name.eq_ignore_ascii_case(&column.name))
                    {
                        return Err(format!("Two columns are named {:?}", column.name));
                    }
                }
                let table = TableRef {
                    schema: None,
                    name: name.to_owned(),
                };
                (table, true, columns)
            }
            Target::Existing => {
                let table = self.table.clone().ok_or("Choose the table to import into")?;
                match &self.columns {
                    Columns::Loaded => {}
                    Columns::Failed(error) => {
                        return Err(format!("Could not read the table's columns: {error}"))
                    }
                    _ => return Err(String::from("Reading the table's columns…")),
                }
                let columns = self
                    .mappings
                    .iter()
                    .filter_map(|mapping| {
                        mapping.source.map(|source| ImportColumn {
                            source,
                            name: mapping.column.name.clone(),
                            kind: mapping.kind,
                        })
                    })
                    .collect();
                (table, false, columns)
            }
        };
        if columns.is_empty() {
            return Err(String::from("Choose at least one column to import"));
        }
        Ok(ImportPlan {
            path: self.path.clone(),
            options: preview.options,
            table,
            create,
            columns,
        })
    }

    /// The table a new import would create already exists.
    fn name_taken(&self, tables: &[TableNode]) -> bool {
        let name = self.new_name.trim();
        tables.iter().any(|node| {
            node.info.table.name.eq_ignore_ascii_case(name)
                && node
                    .info
                    .table
                    .schema
                    .as_deref()
                    .is_none_or(|schema| schema == "public")
        })
    }

    pub fn view<'a>(&'a self, tables: &'a [TableNode], driver: Option<DriverKind>) -> Element<'a, Message> {
        let body: Element<'_, Message> = match self.step {
            Step::Source => self.source_view(),
            Step::Destination => self.destination_view(tables),
            Step::Review => self.review_view(driver),
        };
        let card = column![
            self.header(),
            ui::divider(),
            container(body).padding([18, 22]).width(Fill).height(Fill),
            ui::divider(),
            self.footer(tables, driver),
        ];
        container(card)
            .width(Fill)
            .height(Fill)
            .style(ui::frame(ui::PANEL, ui::LINE))
            .into()
    }

    fn header(&self) -> Element<'_, Message> {
        let file = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let editing = self.phase == Phase::Editing;
        let mut steps = Row::new().spacing(6).align_y(Center);
        for (number, (step, label)) in [
            (Step::Source, "Source"),
            (Step::Destination, "Destination"),
            (Step::Review, "Review & import"),
        ]
        .into_iter()
        .enumerate()
        {
            let current = step == self.step;
            let color = if current { ui::ACCENT } else { ui::SOFT };
            let pill = button(
                row![
                    text(format!("{}", number + 1))
                        .size(12)
                        .font(ui::BOLD)
                        .color(color),
                    text(label).size(12).color(color),
                ]
                .spacing(6),
            )
            .padding([5, 10])
            .style(if current { ui::selected } else { ui::quiet })
            .on_press_maybe(
                (editing && self.can_visit(step)).then_some(Message::Import(ImportAction::Go(step))),
            );
            if number > 0 {
                steps = steps.push(Icon::Right.draw(13.0, ui::MUTED));
            }
            steps = steps.push(pill);
        }
        let close = button(Icon::Close.draw(16.0, ui::SOFT))
            .padding(5)
            .style(ui::quiet)
            .on_press_maybe((!self.is_running()).then_some(Message::Import(ImportAction::Close)));
        let title = column![
            text("Import file").size(17).font(ui::BOLD).color(ui::TEXT),
            text(file).size(12).color(ui::MUTED),
        ]
        .spacing(2);
        container(
            row![
                Icon::Upload.draw(22.0, ui::ACCENT),
                title,
                space().width(Fill),
                steps,
                space().width(18),
                close
            ]
            .spacing(12)
            .align_y(Center),
        )
        .padding([14, 18])
        .into()
    }

    fn footer(&self, tables: &[TableNode], driver: Option<DriverKind>) -> Element<'_, Message> {
        let go = |label, step| {
            button(text(label).size(13))
                .padding([7, 16])
                .style(ui::primary)
                .on_press_maybe(
                    self.can_visit(step)
                        .then_some(Message::Import(ImportAction::Go(step))),
                )
        };
        let back = |step| {
            button(text("Back").size(13))
                .padding([7, 14])
                .style(ui::secondary)
                .on_press(Message::Import(ImportAction::Go(step)))
        };
        let close = |label| {
            button(text(label).size(13))
                .padding([7, 14])
                .style(ui::secondary)
                .on_press(Message::Import(ImportAction::Close))
        };
        let problem = match (self.phase == Phase::Editing, self.step) {
            (true, Step::Destination) => match self.plan() {
                Err(problem) => Some((problem, ui::ORANGE)),
                Ok(_) if self.target == Target::NewTable && self.name_taken(tables) => Some((
                    format!("A table named {:?} already exists", self.new_name.trim()),
                    ui::ORANGE,
                )),
                Ok(_) => None,
            },
            _ => None,
        };
        let mut bar = Row::new().spacing(10).align_y(Center);
        let (message, color) = problem.unwrap_or((
            String::from(if transactional(driver) {
                "Everything is written in one transaction: on any error nothing is imported."
            } else {
                "ClickHouse has no transactions: an error can leave part of the rows in an existing table."
            }),
            ui::MUTED,
        ));
        bar = bar.push(text(message).size(12).color(color));
        bar = bar.push(space().width(Fill));
        match (&self.phase, self.step) {
            (Phase::Editing, Step::Source) => {
                bar = bar.push(close("Cancel")).push(go("Next", Step::Destination));
            }
            (Phase::Editing, Step::Destination) => {
                bar = bar.push(back(Step::Source)).push(go("Next", Step::Review));
            }
            (Phase::Editing, Step::Review) => {
                let start = button(
                    row![Icon::Upload.draw(15.0, ui::BASE), text("Import").size(13)]
                        .spacing(7)
                        .align_y(Center),
                )
                .padding([7, 16])
                .style(ui::primary)
                .on_press_maybe(
                    self.plan()
                        .is_ok()
                        .then_some(Message::Import(ImportAction::Start)),
                );
                bar = bar.push(back(Step::Destination)).push(start);
            }
            (Phase::Running { cancelling, .. }, _) => {
                bar = bar.push(
                    button(
                        text(if *cancelling {
                            "Cancelling…"
                        } else {
                            "Cancel import"
                        })
                        .size(13),
                    )
                    .padding([7, 14])
                    .style(ui::danger)
                    .on_press_maybe((!cancelling).then_some(Message::Import(ImportAction::Cancel))),
                );
            }
            (Phase::Done { .. }, _) => {
                bar = bar.push(close("Close")).push(
                    button(text("Open table").size(13))
                        .padding([7, 16])
                        .style(ui::primary)
                        .on_press(Message::Import(ImportAction::OpenTable)),
                );
            }
            (Phase::Failed(_) | Phase::Cancelled, _) => {
                let retry = button(text("Back to settings").size(13))
                    .padding([7, 14])
                    .style(ui::secondary)
                    .on_press(Message::Import(ImportAction::Go(Step::Destination)));
                bar = bar.push(close("Close")).push(retry);
            }
        }
        container(bar).padding([12, 18]).into()
    }

    fn source_view(&self) -> Element<'_, Message> {
        let browse = ui::action(
            Icon::Folder,
            "Choose another file…",
            Message::Import(ImportAction::Browse),
        )
        .style(ui::secondary);
        let file = row![
            Icon::Table.draw(16.0, ui::BLUE),
            text(self.path.display().to_string())
                .size(13)
                .color(ui::TEXT)
                .width(Fill),
            browse
        ]
        .spacing(10)
        .align_y(Center);
        let preview = match &self.preview {
            None => {
                return column![file, note("Reading the file…", ui::MUTED)]
                    .spacing(16)
                    .into()
            }
            Some(Err(error)) => {
                return column![file, note(format!("Could not read this file: {error}"), ui::RED)]
                    .spacing(16)
                    .into()
            }
            Some(Ok(preview)) => preview,
        };
        let read_as = preview.options;
        let mut options = Row::new().spacing(10).align_y(Center);
        let format = Format::of(&self.path);
        if format == Format::Csv {
            options = options
                .push(text("Separator").size(12).color(ui::SOFT))
                .push(
                    ui::pick_list(
                        DELIMITERS.map(Separator).to_vec(),
                        Some(Separator(read_as.delimiter)),
                        |separator| Message::Import(ImportAction::Delimiter(separator)),
                    )
                    .text_size(12),
                )
                .push(space().width(12));
        }
        if format == Format::Workbook {
            let sheets: Vec<Sheet> = preview
                .sheets
                .iter()
                .enumerate()
                .map(|(index, name)| Sheet {
                    index,
                    name: name.clone(),
                })
                .collect();
            let current = sheets.get(read_as.sheet).cloned();
            options = options
                .push(text("Sheet").size(12).color(ui::SOFT))
                .push(
                    ui::pick_list(sheets, current, |sheet| {
                        Message::Import(ImportAction::Sheet(sheet))
                    })
                    .text_size(12),
                )
                .push(space().width(12));
        }
        if format.has_header_row() {
            options = options.push(
                checkbox(read_as.has_header)
                    .label("First row is the header")
                    .text_size(12)
                    .on_toggle(|header| Message::Import(ImportAction::Header(header))),
            );
        }
        let shown = if preview.rows.len() < PREVIEW_ROWS {
            format!("All {} rows", preview.rows.len())
        } else {
            format!("First {PREVIEW_ROWS} rows")
        };
        let options = options.push(space().width(Fill)).push(
            text(format!(
                "{shown} · {} columns · {}",
                preview.headers.len(),
                file_size(preview.file_size)
            ))
            .size(12)
            .color(ui::MUTED),
        );
        column![file, options, preview_grid(preview)].spacing(14).into()
    }

    fn destination_view<'a>(&'a self, tables: &'a [TableNode]) -> Element<'a, Message> {
        let Some(preview) = self.preview() else {
            return note("Reading the file…", ui::MUTED).into();
        };
        let choice = |target, label, hint| {
            let current = self.target == target;
            button(
                column![
                    text(label)
                        .size(13)
                        .font(ui::BOLD)
                        .color(if current { ui::ACCENT } else { ui::TEXT }),
                    text(hint).size(12).color(ui::MUTED),
                ]
                .spacing(3),
            )
            .padding([10, 14])
            .width(Fill)
            .style(if current { ui::selected } else { ui::secondary })
            .on_press(Message::Import(ImportAction::Target(target)))
        };
        let targets = row![
            choice(
                Target::NewTable,
                "New table",
                "Create a table with the columns below"
            ),
            choice(
                Target::Existing,
                "Existing table",
                "Append the rows to a table you already have"
            ),
        ]
        .spacing(12);
        let detail = match self.target {
            Target::NewTable => self.new_table_view(preview),
            Target::Existing => self.existing_table_view(preview, tables),
        };
        column![targets, detail].spacing(16).into()
    }

    fn new_table_view<'a>(&'a self, preview: &'a Preview) -> Element<'a, Message> {
        let name = row![
            text("Table name").size(12).color(ui::SOFT).width(110),
            text_input("table_name", &self.new_name)
                .on_input(|name| Message::Import(ImportAction::NewName(name)))
                .size(13)
                .padding([6, 9])
                .width(320)
                .style(ui::input),
        ]
        .spacing(10)
        .align_y(Center);
        let mut list = Column::new().spacing(6).push(column_heading([
            ("", 28.0),
            ("COLUMN", 240.0),
            ("TYPE", 250.0),
            ("SAMPLE", 0.0),
        ]));
        for (index, column) in self.new_columns.iter().enumerate() {
            let misfits = misfits(preview, index, column.kind);
            let kind = row![
                ui::pick_list(&ColumnType::ALL[..], Some(column.kind), move |kind| {
                    Message::Import(ImportAction::Kind(index, kind))
                })
                .text_size(12)
                .width(130),
                fit_warning(misfits),
            ]
            .spacing(8)
            .align_y(Center);
            list = list.push(
                row![
                    checkbox(column.include)
                        .on_toggle(move |include| Message::Import(ImportAction::Include(index, include)))
                        .width(28),
                    text_input("column", &column.name)
                        .on_input(move |name| Message::Import(ImportAction::Rename(index, name)))
                        .size(13)
                        .padding([5, 8])
                        .width(240)
                        .style(ui::input),
                    container(kind).width(250),
                    sample(preview, Some(index)),
                ]
                .spacing(12)
                .align_y(Center),
            );
        }
        column![name, ui::divider(), scrollable(list).height(Fill)]
            .spacing(14)
            .into()
    }

    fn existing_table_view<'a>(
        &'a self,
        preview: &'a Preview,
        tables: &'a [TableNode],
    ) -> Element<'a, Message> {
        let choices: Vec<TableChoice> = tables
            .iter()
            .filter(|node| node.info.kind == TableKind::Table)
            .map(|node| TableChoice(node.info.table.clone()))
            .collect();
        let picker = row![
            text("Table").size(12).color(ui::SOFT).width(110),
            ui::pick_list(choices, self.table.clone().map(TableChoice), |table| {
                Message::Import(ImportAction::Table(table))
            })
            .placeholder("Choose a table")
            .text_size(13)
            .width(320),
        ]
        .spacing(10)
        .align_y(Center);
        let body: Element<'_, Message> = match &self.columns {
            Columns::NotChosen => note("Choose the table that receives the rows.", ui::MUTED).into(),
            Columns::Loading => note("Reading the table's columns…", ui::MUTED).into(),
            Columns::Failed(error) => {
                note(format!("Could not read the table's columns: {error}"), ui::RED).into()
            }
            Columns::Loaded => {
                let mut sources = vec![Source {
                    index: None,
                    label: String::from("— skip —"),
                }];
                sources.extend(preview.headers.iter().enumerate().map(|(index, header)| Source {
                    index: Some(index),
                    label: header.clone(),
                }));
                let mut list = Column::new().spacing(6).push(column_heading([
                    ("TABLE COLUMN", 200.0),
                    ("FROM FILE COLUMN", 220.0),
                    ("CONVERT AS", 250.0),
                    ("SAMPLE", 0.0),
                ]));
                for (index, mapping) in self.mappings.iter().enumerate() {
                    let selected = sources
                        .iter()
                        .find(|source| source.index == mapping.source)
                        .cloned();
                    let target = column![
                        text(&mapping.column.name).size(13).color(ui::TEXT),
                        text(&mapping.column.data_type).size(11).color(ui::MUTED),
                    ]
                    .spacing(1)
                    .width(200);
                    let source = ui::pick_list(sources.clone(), selected, move |source| {
                        Message::Import(ImportAction::Map(index, source))
                    })
                    .text_size(12)
                    .width(220);
                    let kind: Element<'_, Message> = match mapping.source {
                        Some(source) => row![
                            ui::pick_list(&ColumnType::ALL[..], Some(mapping.kind), move |kind| {
                                Message::Import(ImportAction::MapKind(index, kind))
                            })
                            .text_size(12)
                            .width(130),
                            fit_warning(misfits(preview, source, mapping.kind)),
                        ]
                        .spacing(8)
                        .align_y(Center)
                        .into(),
                        None => text(if mapping.column.nullable {
                            "Left empty (default or NULL)"
                        } else {
                            "Left to its default"
                        })
                        .size(12)
                        .color(ui::MUTED)
                        .into(),
                    };
                    list = list.push(
                        row![
                            target,
                            source,
                            container(kind).width(250),
                            sample(preview, mapping.source)
                        ]
                        .spacing(12)
                        .align_y(Center),
                    );
                }
                scrollable(list).height(Fill).into()
            }
        };
        column![picker, ui::divider(), body].spacing(14).into()
    }

    fn review_view(&self, driver: Option<DriverKind>) -> Element<'_, Message> {
        let plan = match self.plan() {
            Ok(plan) => plan,
            Err(problem) => return note(problem, ui::ORANGE).into(),
        };
        let table = TableChoice(plan.table.clone()).to_string();
        let status: Element<'_, Message> = match &self.phase {
            Phase::Editing => {
                let action = if plan.create {
                    format!("Create the table {table:?} and import every row into it.")
                } else {
                    format!("Append every row to the table {table:?}.")
                };
                let mut summary = column![
                    text(action).size(14).color(ui::TEXT),
                    text(format!(
                        "{} of {} file columns · {}",
                        plan.columns.len(),
                        self.preview().map_or(0, |preview| preview.headers.len()),
                        file_size(self.preview().map_or(0, |preview| preview.file_size)),
                    ))
                    .size(12)
                    .color(ui::MUTED),
                    note(
                        if transactional(driver) {
                            "Nothing changes until the whole file is in: if a value does not fit, or you \
                             cancel, the transaction is rolled back and the database is left as it was."
                        } else if plan.create {
                            "If a value does not fit, or you cancel, the new table is removed again."
                        } else {
                            "Rows are added in steps of about 16 MB. If a later value does not fit, or you \
                             cancel, the rows of the earlier steps stay in the table."
                        },
                        ui::SOFT
                    ),
                ]
                .spacing(10);
                if let (true, Some(driver)) = (plan.create, driver) {
                    summary = summary.push(code(plan.create_sql(driver)));
                }
                summary.into()
            }
            Phase::Running { progress, cancelling } => {
                let rows = progress.map_or(0, |progress| progress.rows);
                // Only CSV files tell how much is left before the end.
                let fraction = progress
                    .filter(|progress| progress.total_bytes > 0)
                    .map(|progress| progress.bytes as f32 / progress.total_bytes as f32);
                let read = match fraction {
                    Some(fraction) => format!("{rows} rows read · {:.0} %", fraction * 100.0),
                    None => format!("{rows} rows read"),
                };
                column![
                    text(if *cancelling {
                        if transactional(driver) {
                            "Cancelling and rolling back…"
                        } else {
                            "Cancelling…"
                        }
                    } else {
                        "Importing…"
                    })
                    .size(14)
                    .color(ui::TEXT),
                    progress_bar(0.0..=1.0, fraction.unwrap_or(0.0))
                        .girth(8)
                        .style(|_: &Theme| progress_bar::Style {
                            background: ui::RAISED.into(),
                            bar: ui::ACCENT.into(),
                            border: Border::default().rounded(4),
                        }),
                    text(read).size(12).color(ui::MUTED),
                ]
                .spacing(10)
                .into()
            }
            Phase::Done { rows } => outcome(
                Icon::Table,
                ui::ACCENT,
                format!("Imported {rows} rows into {table}"),
                if transactional(driver) {
                    "The transaction was committed."
                } else {
                    "The server confirmed every row."
                },
            ),
            Phase::Failed(error) => outcome(
                Icon::Close,
                ui::RED,
                String::from(if transactional(driver) {
                    "The import failed and was rolled back"
                } else {
                    "The import failed"
                }),
                error,
            ),
            Phase::Cancelled => outcome(
                Icon::Stop,
                ui::ORANGE,
                String::from("Import cancelled"),
                if transactional(driver) {
                    "The transaction was rolled back: nothing was imported."
                } else {
                    "Nothing was imported."
                },
            ),
        };
        container(status).max_width(760).into()
    }
}

/// ClickHouse is the only engine where a failed import can leave rows behind.
fn transactional(driver: Option<DriverKind>) -> bool {
    driver != Some(DriverKind::ClickHouse)
}

fn outcome<'a>(icon: Icon, color: ui::Tone, title: String, detail: &'a str) -> Element<'a, Message> {
    row![
        icon.draw(22.0, color),
        column![
            text(title).size(15).font(ui::BOLD).color(ui::TEXT),
            text(detail).size(13).color(ui::SOFT),
        ]
        .spacing(4)
    ]
    .spacing(12)
    .into()
}

fn note<'a>(message: impl text::IntoFragment<'a>, color: ui::Tone) -> iced::widget::Text<'a> {
    text(message).size(13).color(color)
}

fn code(sql: String) -> Element<'static, Message> {
    container(text(sql).size(12).font(Font::MONOSPACE).color(ui::SOFT))
        .padding([10, 12])
        .width(Fill)
        .style(ui::frame(ui::BASE, ui::LINE))
        .into()
}

/// Column titles over a list; the last one takes the remaining width.
fn column_heading<const N: usize>(labels: [(&'static str, f32); N]) -> Element<'static, Message> {
    let mut heading = Row::new().spacing(12);
    for (label, width) in labels {
        heading = heading.push(ui::heading(label).width(if width > 0.0 { width.into() } else { Fill }));
    }
    heading.into()
}

/// Preview values in column `index` that `kind` cannot convert.
fn misfits(preview: &Preview, index: usize, kind: ColumnType) -> usize {
    preview
        .rows
        .iter()
        .filter_map(|row| row.get(index))
        .filter(|value| kind.parse(value).is_err())
        .count()
}

fn fit_warning(misfits: usize) -> Element<'static, Message> {
    if misfits == 0 {
        return space().into();
    }
    text(format!("{misfits} preview values do not fit"))
        .size(11)
        .color(ui::RED)
        .into()
}

fn sample(preview: &Preview, index: Option<usize>) -> Element<'_, Message> {
    let value = index
        .and_then(|index| {
            preview
                .rows
                .iter()
                .filter_map(|row| row.get(index))
                .find(|value| !value.trim().is_empty())
        })
        .map_or(String::new(), |value| one_line(value));
    text(value)
        .size(12)
        .color(ui::MUTED)
        .wrapping(text::Wrapping::None)
        .into()
}

/// A value for a one-line cell: line breaks as `↵`, tabs as spaces.
fn one_line(value: &str) -> String {
    value
        .replace("\r\n", "↵")
        .replace(['\n', '\r'], "↵")
        .replace('\t', " ")
}

fn preview_grid(preview: &Preview) -> Element<'_, Message> {
    let cell = |content: Element<'static, Message>| container(content).width(CELL_WIDTH).padding([5, 8]);
    let mut heading = Row::new();
    for (name, kind) in preview.headers.iter().zip(&preview.types) {
        heading = heading.push(cell(
            column![
                text(name.clone())
                    .size(12)
                    .font(ui::BOLD)
                    .color(ui::TEXT)
                    .wrapping(text::Wrapping::None),
                text(kind.to_string()).size(11).color(ui::ACCENT),
            ]
            .spacing(1)
            .into(),
        ));
    }
    let mut rows = Column::new().push(container(heading).style(ui::surface(ui::RAISED)));
    for (number, values) in preview.rows.iter().enumerate() {
        let mut line = Row::new();
        for value in values {
            line = line.push(cell(
                text(one_line(value))
                    .size(12)
                    .color(if value.is_empty() { ui::MUTED } else { ui::SOFT })
                    .wrapping(text::Wrapping::None)
                    .into(),
            ));
        }
        let shade = if number % 2 == 0 { ui::BASE } else { ui::PANEL };
        rows = rows.push(container(line).style(ui::surface(shade)));
    }
    container(
        scrollable(rows)
            .direction(Direction::Both {
                vertical: Scrollbar::new().width(6).scroller_width(6),
                horizontal: Scrollbar::new().width(6).scroller_width(6),
            })
            .width(Fill)
            .height(Fill),
    )
    .style(ui::frame(ui::BASE, ui::LINE))
    .into()
}

fn file_size(bytes: u64) -> String {
    match bytes {
        0..1_024 => format!("{bytes} B"),
        1_024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1_024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

/// A table name from the file name: `Sales 2024.csv` → `sales_2024`.
fn table_name_for(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let name: String = stem
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    let name = name.trim_matches('_');
    if name.is_empty() {
        String::from("imported")
    } else {
        name.to_owned()
    }
}

/// Files dropped on the window that always open this wizard. JSON and Parquet
/// files can also be queried in DuckDB.
pub fn is_import_file(path: &Path) -> bool {
    match Format::of(path) {
        Format::Workbook => true,
        Format::Csv => path.extension().is_some_and(|extension| {
            extension.eq_ignore_ascii_case("csv") || extension.eq_ignore_ascii_case("tsv")
        }),
        Format::Json | Format::Parquet => false,
    }
}

pub async fn pick_import_file() -> Option<PathBuf> {
    const CSV: &[&str] = &["csv", "tsv", "txt"];
    const WORKBOOK: &[&str] = &["xlsx", "xlsm", "xlsb", "xls", "ods"];
    const JSON: &[&str] = &["json", "jsonl", "ndjson"];
    const PARQUET: &[&str] = &["parquet", "pq"];
    rfd::AsyncFileDialog::new()
        .set_title("Import file")
        .add_filter(
            "CSV, Excel, JSON and Parquet",
            &[CSV, WORKBOOK, JSON, PARQUET].concat(),
        )
        .add_filter("CSV", CSV)
        .add_filter("Excel and OpenDocument", WORKBOOK)
        .add_filter("JSON", JSON)
        .add_filter("Parquet", PARQUET)
        .add_filter("All files", &["*"])
        .pick_file()
        .await
        .map(|file| file.path().to_path_buf())
}

/// Reads the preview on a blocking thread.
pub async fn load_preview(path: PathBuf, options: Option<Options>) -> Result<Preview, String> {
    match tokio::task::spawn_blocking(move || castordb_core::import::preview(&path, options)).await {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(error) => Err(format!("background task failed: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use castordb_core::TableInfo;

    fn preview() -> Preview {
        Preview {
            options: Options {
                delimiter: b',',
                has_header: true,
                sheet: 0,
            },
            sheets: Vec::new(),
            headers: vec!["Id".into(), "Full name".into(), "score".into()],
            rows: vec![
                vec!["1".into(), "Ann".into(), "9.5".into()],
                vec!["2".into(), "Bo".into(), "x".into()],
            ],
            types: vec![ColumnType::Integer, ColumnType::Text, ColumnType::Text],
            file_size: 40,
        }
    }

    fn wizard() -> ImportWizard {
        let (mut wizard, effect) = ImportWizard::new(9, PathBuf::from("C:/data/Sales 2024.csv"));
        assert!(matches!(
            effect,
            Effect::Preview {
                generation: 1,
                options: None,
                ..
            }
        ));
        wizard.update(ImportAction::Previewed(1, Ok(preview())));
        wizard
    }

    #[test]
    fn a_new_table_is_named_after_the_file_and_checked() {
        let mut wizard = wizard();
        assert_eq!(wizard.new_name, "sales_2024");
        let plan = wizard.plan().expect("plan");
        assert!(plan.create);
        assert_eq!(plan.columns.len(), 3);

        wizard.update(ImportAction::Include(0, false));
        wizard.update(ImportAction::Rename(2, String::from("FULL NAME")));
        assert_eq!(
            wizard.plan(),
            Err(String::from("Two columns are named \"FULL NAME\""))
        );
        wizard.update(ImportAction::Rename(2, String::from("points")));
        wizard.update(ImportAction::Kind(2, ColumnType::Decimal));
        let plan = wizard.plan().expect("plan");
        assert_eq!(
            plan.columns
                .iter()
                .map(|c| (c.source, c.name.as_str()))
                .collect::<Vec<_>>(),
            [(1, "Full name"), (2, "points")]
        );
        assert_eq!(misfits(&preview(), 2, ColumnType::Decimal), 1);

        let node = TableNode::new(TableInfo {
            table: TableRef {
                schema: None,
                name: "SALES_2024".into(),
            },
            kind: TableKind::Table,
        });
        assert!(wizard.name_taken(&[node]));
    }

    #[test]
    fn existing_columns_are_matched_by_name() {
        let mut wizard = wizard();
        wizard.update(ImportAction::Target(Target::Existing));
        assert!(wizard.plan().is_err());
        let table = TableRef {
            schema: Some("public".into()),
            name: "people".into(),
        };
        let effect = wizard.update(ImportAction::Table(TableChoice(table.clone())));
        assert_eq!(effect, Effect::LoadColumns(table.clone()));
        let column = |name: &str, data_type: &str| ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            primary_key: false,
        };
        let columns = [
            column("id", "bigint"),
            column("full_name", "text"),
            column("note", "text"),
        ];
        wizard.columns_loaded(None, &table, Ok(&columns));
        let plan = wizard.plan().expect("plan");
        assert!(!plan.create);
        assert_eq!(
            plan.columns
                .iter()
                .map(|c| (c.source, c.name.as_str(), c.kind))
                .collect::<Vec<_>>(),
            [(0, "id", ColumnType::Integer), (1, "full_name", ColumnType::Text)]
        );
    }

    #[test]
    fn import_runs_cancels_and_ignores_edits_meanwhile() {
        let mut wizard = wizard();
        wizard.update(ImportAction::Go(Step::Review));
        assert_eq!(wizard.step, Step::Review);
        assert!(matches!(wizard.update(ImportAction::Start), Effect::Start(_)));
        assert!(wizard.is_running());
        assert_eq!(
            wizard.update(ImportAction::NewName(String::from("other"))),
            Effect::None
        );
        assert_eq!(wizard.new_name, "sales_2024");
        assert_eq!(wizard.update(ImportAction::Close), Effect::None);
        assert_eq!(wizard.update(ImportAction::Cancel), Effect::Cancel(9));
        wizard.on_cancelled();
        assert_eq!(wizard.update(ImportAction::Close), Effect::Close);
        wizard.update(ImportAction::Go(Step::Destination));
        assert_eq!((wizard.step, &wizard.phase), (Step::Destination, &Phase::Editing));
        wizard.update(ImportAction::Go(Step::Review));
        wizard.update(ImportAction::Start);
        wizard.on_finished(2);
        wizard.update(ImportAction::Go(Step::Destination));
        assert_eq!(wizard.phase, Phase::Done { rows: 2 });
    }

    #[test]
    fn stale_previews_are_ignored() {
        let mut wizard = wizard();
        let effect = wizard.update(ImportAction::Delimiter(Separator(b';')));
        assert!(matches!(
            effect,
            Effect::Preview {
                generation: 2,
                options: Some(Options {
                    delimiter: b';',
                    has_header: true,
                    sheet: 0
                }),
                ..
            }
        ));
        wizard.update(ImportAction::Previewed(1, Err(String::from("old"))));
        assert!(wizard.preview.is_none());
        for name in ["a/b.CSV", "b.tsv", "b.XLSX", "b.ods"] {
            assert!(is_import_file(Path::new(name)), "{name}");
        }
        assert_eq!(one_line("a\r\nb\nc\td"), "a↵b↵c d");
        for name in ["a/b.sql", "b.json", "b.parquet", "b.db", "csv"] {
            assert!(!is_import_file(Path::new(name)), "{name}");
        }
    }
}
