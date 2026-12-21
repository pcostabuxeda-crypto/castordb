//! Which renderer draws the window. Software rendering (tiny-skia) needs about
//! 12 MiB where the GPU driver takes about 200 MiB (docs/benchmarks.md); the
//! GPU (wgpu) uses less CPU while scrolling on large screens. Iced reads the
//! choice from `ICED_BACKEND` once at startup, so a change applies after a restart.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

const VARIABLE: &str = "ICED_BACKEND";
const FILE_NAME: &str = "rendering.toml";

static SET_BY_USER: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Renderer {
    #[default]
    Software,
    Gpu,
}

impl Renderer {
    /// Iced backends to try in order; the other one is the fallback.
    fn backends(self) -> &'static str {
        match self {
            Self::Software => "tiny-skia,wgpu",
            Self::Gpu => "wgpu,tiny-skia",
        }
    }

    /// The renderer this process asked Iced for.
    pub fn current() -> Self {
        Self::from_backends(&std::env::var(VARIABLE).unwrap_or_default())
    }

    fn from_backends(backends: &str) -> Self {
        if backends.trim_start().starts_with("wgpu") {
            Self::Gpu
        } else {
            Self::Software
        }
    }
}

/// Runs in `main` before the window opens. An `ICED_BACKEND` the user set wins.
pub fn apply() {
    if std::env::var_os(VARIABLE).is_some() {
        SET_BY_USER.store(true, Ordering::Relaxed);
        return;
    }
    // shortcut: an unreadable file falls back to software rendering silently,
    // since there is no window yet to show a notice in.
    let renderer = Store::default_location()
        .and_then(|store| store.load().ok())
        .unwrap_or_default();
    std::env::set_var(VARIABLE, renderer.backends());
}

/// True when the user's own `ICED_BACKEND` picks the renderer, not the saved choice.
pub fn overridden() -> bool {
    SET_BY_USER.load(Ordering::Relaxed)
}

#[derive(Serialize, Deserialize)]
struct File {
    renderer: String,
}

/// `<config dir>/CastorDB/rendering.toml`.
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

    /// The saved choice; a missing file or an unknown value means software.
    pub fn load(&self) -> std::io::Result<Renderer> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Renderer::default()),
            Err(error) => return Err(error),
        };
        let file: File = toml::from_str(&text).map_err(std::io::Error::other)?;
        Ok(match file.renderer.as_str() {
            "gpu" => Renderer::Gpu,
            _ => Renderer::Software,
        })
    }

    /// Writes a temporary file and renames it, so the file is never half written.
    pub fn save(&self, renderer: Renderer) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = File {
            renderer: match renderer {
                Renderer::Software => "software",
                Renderer::Gpu => "gpu",
            }
            .into(),
        };
        let text = toml::to_string(&file).map_err(std::io::Error::other)?;
        let temporary = self.path.with_extension("toml.tmp");
        std::fs::write(&temporary, text)?;
        std::fs::rename(&temporary, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_survives_a_restart_and_bad_values_fall_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("CastorDB").join(FILE_NAME);
        let store = Store::at(path.clone());
        assert_eq!(store.load().unwrap(), Renderer::Software);
        store.save(Renderer::Gpu).unwrap();
        assert_eq!(store.load().unwrap(), Renderer::Gpu);
        std::fs::write(&path, "renderer = \"vulkan\"\n").unwrap();
        assert_eq!(store.load().unwrap(), Renderer::Software);
    }

    #[test]
    fn backends_name_the_choice_first_and_read_back() {
        for renderer in [Renderer::Software, Renderer::Gpu] {
            assert_eq!(Renderer::from_backends(renderer.backends()), renderer);
        }
        assert_eq!(Renderer::from_backends(""), Renderer::Software);
        assert_eq!(Renderer::from_backends("wgpu"), Renderer::Gpu);
    }
}
