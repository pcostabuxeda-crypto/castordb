//! Connection settings. The live session keeps its own copy until reconnect.
use crate::design as ui;
use iced::Color;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Environment {
    #[default]
    Development,
    Staging,
    Production,
}

impl std::fmt::Display for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Development => "Development",
            Self::Staging => "Staging",
            Self::Production => "Production",
        })
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Safety {
    pub environment: Environment,
    pub read_only: bool,
    pub color: String,
}

impl Safety {
    pub fn label(&self) -> String {
        let access = if self.read_only {
            "Read only"
        } else {
            "Read / write"
        };
        format!("{}  ·  {access}", self.environment)
    }

    pub fn tint(&self) -> Color {
        match self.environment {
            Environment::Development => ui::ACCENT.get(),
            Environment::Staging => ui::ORANGE.get(),
            Environment::Production => ui::RED.get(),
        }
    }

    pub fn custom_color(&self) -> Option<Color> {
        let hex = self.color.trim();
        let hex = hex.strip_prefix('#').unwrap_or(hex);
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let rgb = u32::from_str_radix(hex, 16).ok()?;
        Some(Color::from_rgb8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8))
    }

    pub fn accent(&self) -> Color {
        self.custom_color().unwrap_or_else(|| self.tint())
    }
}
