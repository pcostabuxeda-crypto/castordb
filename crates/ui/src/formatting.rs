//! The editor's SQL formatter: its options, the file that keeps them and the
//! options strip under the editor toolbar. Formatting itself is
//! [`castordb_core::format`]; it never sends anything to the database.

use std::path::PathBuf;

use castordb_core::format::{FormatOptions, KeywordCase};
use iced::widget::{button, container, row, space, text};
use iced::{Center, Element, Fill};
use serde::{Deserialize, Serialize};

use crate::app::Message;
use crate::design as ui;

pub const SHORTCUT: &str = if cfg!(target_os = "macos") {
    "Shift+Option+F"
} else {
    "Shift+Alt+F"
};

const FILE_NAME: &str = "formatter.toml";

#[derive(Debug, Clone)]
pub enum Action {
    /// Format the selection, or the whole script without one.
    Run,
    ToggleOptions,
    Indent(usize),
    Keywords(KeywordCase),
    Loaded(Result<FormatOptions, String>),
    Saved(Result<(), String>),
}

pub fn msg(action: Action) -> Message {
    Message::Format(action)
}

/// Shift+Alt+F (Shift+Option+F on macOS), whatever character the layout types.
pub fn shortcut(
    key: &iced::keyboard::Key,
    physical: iced::keyboard::key::Physical,
    modifiers: iced::keyboard::Modifiers,
) -> bool {
    use iced::keyboard::key::{Code, Physical};
    let f = physical == Physical::Code(Code::KeyF)
        || matches!(key.as_ref(), iced::keyboard::Key::Character(c) if c.eq_ignore_ascii_case("f"));
    f && modifiers.shift() && modifiers.alt() && !modifiers.command()
}

#[derive(Serialize, Deserialize)]
struct File {
    indent: usize,
    keywords: String,
}

/// `<config dir>/CastorDB/formatter.toml`.
#[derive(Debug, Clone)]
pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn default_location() -> Option<Self> {
        directories::ProjectDirs::from("", "", "CastorDB")
            .map(|dirs| Self::at(dirs.config_dir().join(FILE_NAME)))
    }

    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    /// The saved options; a missing file, or values the editor does not
    /// offer, fall back to the defaults.
    pub fn load(&self) -> std::io::Result<FormatOptions> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(FormatOptions::default()),
            Err(error) => return Err(error),
        };
        let file: File = toml::from_str(&text).map_err(std::io::Error::other)?;
        let defaults = FormatOptions::default();
        Ok(FormatOptions {
            indent: if matches!(file.indent, 2 | 4) {
                file.indent
            } else {
                defaults.indent
            },
            keywords: match file.keywords.as_str() {
                "lower" => KeywordCase::Lower,
                _ => KeywordCase::Upper,
            },
        })
    }

    /// Writes a temporary file and renames it, so the file is never half written.
    pub fn save(&self, options: FormatOptions) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = File {
            indent: options.indent,
            keywords: match options.keywords {
                KeywordCase::Upper => "upper",
                KeywordCase::Lower => "lower",
            }
            .into(),
        };
        let text = toml::to_string(&file).map_err(std::io::Error::other)?;
        let temporary = self.path.with_extension("toml.tmp");
        std::fs::write(&temporary, text)?;
        std::fs::rename(&temporary, &self.path)
    }
}

fn choice(label: &str, active: bool, action: Action) -> Element<'_, Message> {
    button(text(label).size(12))
        .padding([4, 10])
        .style(if active { ui::selected } else { ui::quiet })
        .on_press(msg(action))
        .into()
}

/// Indentation and keyword case, shown under the toolbar while open.
pub fn options(options: FormatOptions) -> Element<'static, Message> {
    let upper = options.keywords == KeywordCase::Upper;
    container(
        row![
            ui::heading("INDENT"),
            choice("2 spaces", options.indent == 2, Action::Indent(2)),
            choice("4 spaces", options.indent == 4, Action::Indent(4)),
            space().width(14),
            ui::heading("KEYWORDS"),
            choice("UPPER", upper, Action::Keywords(KeywordCase::Upper)),
            choice("lower", !upper, Action::Keywords(KeywordCase::Lower)),
            space().width(Fill),
            text(format!(
                "Selection or whole script · {SHORTCUT} · SQL is never run"
            ))
            .size(12)
            .color(ui::MUTED),
        ]
        .spacing(6)
        .align_y(Center),
    )
    .padding([6, 14])
    .width(Fill)
    .style(ui::surface(ui::RAISED))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_survive_a_restart_and_bad_values_fall_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("CastorDB").join(FILE_NAME));
        assert_eq!(store.load().unwrap(), FormatOptions::default());
        let options = FormatOptions {
            indent: 4,
            keywords: KeywordCase::Lower,
        };
        store.save(options).unwrap();
        assert_eq!(store.load().unwrap(), options);
        std::fs::write(
            dir.path().join("CastorDB").join(FILE_NAME),
            "indent = 3\nkeywords = \"title\"\n",
        )
        .unwrap();
        assert_eq!(store.load().unwrap(), FormatOptions::default());
    }

    #[test]
    fn shortcut_is_shift_alt_f_on_any_layout() {
        use iced::keyboard::key::{Code, Physical};
        use iced::keyboard::{Key, Modifiers};
        let f = Physical::Code(Code::KeyF);
        let shift_alt = Modifiers::SHIFT | Modifiers::ALT;
        assert!(shortcut(&Key::Character("f".into()), f, shift_alt));
        // macOS types "Ï" for Shift+Option+F; the physical key still counts.
        assert!(shortcut(&Key::Character("Ï".into()), f, shift_alt));
        assert!(!shortcut(&Key::Character("f".into()), f, Modifiers::SHIFT));
        assert!(!shortcut(
            &Key::Character("f".into()),
            f,
            shift_alt | Modifiers::COMMAND
        ));
    }
}
