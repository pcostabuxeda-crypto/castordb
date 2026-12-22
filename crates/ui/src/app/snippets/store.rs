//! Only explicitly saved templates live on disk. Examples and substitutions are transient.
use super::Snippet;
use serde::{Deserialize, Serialize};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

const LIMIT: usize = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u8,
    snippets: Vec<Snippet>,
}

pub(super) fn location() -> Result<PathBuf, String> {
    directories::ProjectDirs::from("", "", "CastorDB")
        .map(|dirs| dirs.data_dir().join("snippets.json"))
        .ok_or_else(|| "Could not locate the CastorDB data folder.".into())
}

fn io(error: std::io::Error) -> String {
    format!("Snippet file error. {error}")
}

fn read(path: &Path) -> Result<Option<Vec<Snippet>>, String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(error)),
    };
    let mut bytes = vec![];
    file.take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() > LIMIT {
        return Err("Snippet files cannot exceed 4 MiB.".into());
    }
    let file: File = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "Invalid snippet library at line {}, column {}.",
            error.line(),
            error.column()
        )
    })?;
    if file.version != 1 {
        return Err("This snippet library version is not supported.".into());
    }
    let mut keys = std::collections::HashSet::new();
    for item in &file.snippets {
        item.validate()?;
        if !keys.insert(item.key()) {
            return Err("Duplicate snippet names in the same folder.".into());
        }
    }
    Ok(Some(file.snippets))
}

pub(super) fn load(path: &Path) -> Result<Vec<Snippet>, String> {
    Ok(read(path)?.unwrap_or_default())
}

pub(super) fn import(path: &Path, mut items: Vec<Snippet>) -> Result<Vec<Snippet>, String> {
    let imported = read(path)?.ok_or("The selected file no longer exists.")?;
    // Both files already have unique keys. Index once, even for large imports.
    let existing: std::collections::HashMap<_, _> = items
        .iter()
        .enumerate()
        .map(|(index, item)| (item.key(), index))
        .collect();
    for item in imported {
        if let Some(&index) = existing.get(&item.key()) {
            if items[index] != item {
                return Err(
                    "A different snippet already has that name in this folder. Rename it before importing."
                        .into(),
                );
            }
        } else {
            items.push(item);
        }
    }
    Ok(items)
}

pub(super) fn write(path: &Path, items: &[Snippet]) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(&File {
        version: 1,
        snippets: items.to_vec(),
    })
    .map_err(|_| "Could not encode the snippet library.")?;
    if data.len() > LIMIT {
        return Err("Snippet files cannot exceed 4 MiB.".into());
    }
    let dir = path.parent().ok_or("Choose a folder for the snippet file.")?;
    std::fs::create_dir_all(dir).map_err(io)?;
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
    file.write_all(&data).map_err(io)?;
    file.flush().map_err(io)?;
    file.persist(path).map_err(|err| io(err.error))?;
    Ok(())
}

pub(super) fn save(path: &Path, original: &[Snippet], items: &[Snippet]) -> Result<(), String> {
    if load(path)? != original {
        return Err("The library changed on disk. Reopen SQL snippets before saving.".into());
    }
    write(path, items)
}
