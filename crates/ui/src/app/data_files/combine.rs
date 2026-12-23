//! Combine files of one format by column name, with DuckDB's `union_by_name`.
use super::{literal, reader, Field, SAMPLE};
use castordb_core::{types::quote_identifier, Page};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The preview takes rows from this many files, so it shows more than the first one.
pub(super) const SAMPLED_FILES: usize = 10;

pub(super) struct Combined {
    pub paths: Vec<PathBuf>,
    /// Adds a column with the name of each row's source file.
    pub origin: bool,
    /// Column names and types of each file, as DuckDB reads it on its own.
    pub schemas: Vec<Vec<(String, String)>>,
}

fn base(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn format(path: &Path) -> &'static str {
    match reader(path) {
        Some("read_csv_auto") => "CSV",
        Some("read_parquet") => "Parquet",
        _ => "JSON",
    }
}

impl Combined {
    pub fn new(paths: Vec<PathBuf>) -> Result<Self, String> {
        let [first, rest @ ..] = paths.as_slice() else {
            return Err("Select two or more files to combine.".into());
        };
        if rest.is_empty() {
            return Err("Select two or more files to combine.".into());
        }
        if let Some(other) = rest.iter().find(|p| format(p) != format(first)) {
            return Err(format!(
                "Only files of one format can be combined. {} is {} and {} is {}.",
                base(first),
                format(first),
                base(other),
                format(other)
            ));
        }
        Ok(Self {
            paths,
            origin: false,
            schemas: vec![],
        })
    }

    /// File names, or full paths when two files share a name.
    fn unique_names(&self) -> bool {
        let mut seen = HashSet::new();
        self.paths.iter().all(|p| seen.insert(base(p)))
    }

    fn label(&self, file: usize) -> String {
        if self.unique_names() {
            base(&self.paths[file])
        } else {
            self.paths[file].display().to_string()
        }
    }

    /// A few file names for a message.
    pub fn files(&self, files: &[usize]) -> String {
        let shown: Vec<_> = files.iter().take(3).map(|&i| self.label(i)).collect();
        match files.len() - shown.len() {
            0 => shown.join(", "),
            more => format!("{} and {more} more", shown.join(", ")),
        }
    }

    /// `source_file`, or a numbered name when a file already has that column.
    pub fn origin_name(&self) -> String {
        let taken: HashSet<_> = self
            .schemas
            .iter()
            .flatten()
            .map(|(name, _)| name.to_lowercase())
            .collect();
        let mut name = "source_file".to_owned();
        let mut n = 2;
        while taken.contains(&name) {
            name = format!("source_file_{n}");
            n += 1;
        }
        name
    }

    /// Every column, or only `columns`. The source file goes first, so a wide
    /// dataset still shows it in the preview.
    pub fn projection(&self, columns: Option<&[&str]>) -> String {
        let origin = self.origin_name();
        let name = quote_identifier(&origin);
        let value = if self.unique_names() {
            format!("parse_filename({name}) AS {name}")
        } else {
            name.clone()
        };
        match columns {
            None if self.origin => format!("{value}, * EXCLUDE ({name})"),
            None => "*".into(),
            Some(columns) => columns
                .iter()
                .map(|column| {
                    if self.origin && *column == origin {
                        value.clone()
                    } else {
                        quote_identifier(column)
                    }
                })
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    pub fn relation(&self) -> Result<String, String> {
        self.read(self.origin)
    }

    fn read(&self, with_file: bool) -> Result<String, String> {
        let reader = self
            .paths
            .first()
            .and_then(|p| reader(p))
            .ok_or("Choose a Parquet, CSV or JSON file.")?;
        let files = self
            .paths
            .iter()
            .map(|p| literal(p))
            .collect::<Result<Vec<_>, _>>()?
            .join(",\n    ");
        let file = if with_file {
            format!(", filename = '{}'", self.origin_name())
        } else {
            String::new()
        };
        Ok(format!(
            "{reader}([\n    {files}\n  ], union_by_name = true{file})"
        ))
    }

    /// Rows from each of the first files. A plain LIMIT would only show the first one.
    pub fn preview_sql(&self) -> Result<String, String> {
        let source = self.read(true)?;
        let name = quote_identifier(&self.origin_name());
        let projection = if self.origin {
            self.projection(None)
        } else {
            format!("* EXCLUDE ({name})")
        };
        let files = self.paths.len().min(SAMPLED_FILES);
        let rows = SAMPLE.div_ceil(files);
        let parts = self
            .paths
            .iter()
            .take(files)
            .map(|path| {
                Ok(format!(
                    "(SELECT {projection} FROM {source} WHERE {name} = {} LIMIT {rows})",
                    literal(path)?
                ))
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(parts.join("\nUNION ALL\n"))
    }

    /// The columns of every file, read separately.
    pub fn schemas_sql(&self) -> Result<String, String> {
        let parts = self
            .paths
            .iter()
            .enumerate()
            .map(|(i, path)| {
                Ok(format!(
                    "SELECT {i} AS file, column_name, column_type FROM (DESCRIBE SELECT * FROM {})",
                    super::relation(path)?
                ))
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(parts.join("\nUNION ALL\n"))
    }

    pub fn add_schemas(&mut self, page: &Page) -> Result<(), String> {
        self.schemas.resize(self.paths.len(), vec![]);
        for row in &page.rows {
            let [file, name, kind] = row.as_slice() else {
                return Err("Incomplete DuckDB column list.".into());
            };
            let columns = file
                .to_text()
                .parse::<usize>()
                .ok()
                .and_then(|i| self.schemas.get_mut(i))
                .ok_or("Invalid DuckDB column list.")?;
            columns.push((name.to_text().into_owned(), kind.to_text().into_owned()));
        }
        Ok(())
    }

    /// What does not line up between the files, one line per finding.
    /// `fields` gives the combined types once the preview has them.
    pub fn differences(&self, fields: &[Field]) -> Vec<String> {
        struct Column<'a> {
            name: &'a str,
            types: Vec<(&'a str, Vec<usize>)>,
        }
        let mut columns: Vec<Column> = Vec::new();
        let mut index = HashMap::new();
        for (file, schema) in self.schemas.iter().enumerate() {
            for (name, kind) in schema {
                // DuckDB matches column names without case.
                let at = *index.entry(name.to_lowercase()).or_insert_with(|| {
                    columns.push(Column { name, types: vec![] });
                    columns.len() - 1
                });
                let types = &mut columns[at].types;
                match types.iter_mut().find(|(known, _)| known == kind) {
                    Some((_, files)) => files.push(file),
                    None => types.push((kind, vec![file])),
                }
            }
        }
        let mut shares = vec![false; self.paths.len()];
        let mut lines = Vec::new();
        for Column { name, types } in &columns {
            let present: HashSet<usize> = types.iter().flat_map(|(_, files)| files).copied().collect();
            if present.len() > 1 {
                for &file in &present {
                    shares[file] = true;
                }
            }
            if types.len() > 1 {
                let kinds: Vec<_> = types
                    .iter()
                    .map(|(kind, files)| format!("{} in {}", super::view::short(kind, 40), self.files(files)))
                    .collect();
                let combined = fields
                    .iter()
                    .find(|f| f.name.eq_ignore_ascii_case(name))
                    .map(|f| format!(". Read as {}", f.data_type))
                    .unwrap_or_default();
                lines.push(format!("{name}: {}{combined}.", kinds.join("; ")));
            }
            let missing: Vec<_> = (0..self.paths.len()).filter(|i| !present.contains(i)).collect();
            if !missing.is_empty() {
                lines.push(format!(
                    "{name}: not in {}. Those rows show NULL.",
                    self.files(&missing)
                ));
            }
        }
        let strangers: Vec<_> = (0..shares.len()).filter(|&i| !shares[i]).collect();
        if !strangers.is_empty() {
            lines.insert(
                0,
                format!(
                    "No column names in common with the other files: {}. Check that they belong together.",
                    self.files(&strangers)
                ),
            );
        }
        lines
    }
}
