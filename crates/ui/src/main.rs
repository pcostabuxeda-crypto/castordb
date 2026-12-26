// Hide the console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod activity;
mod app;
mod backup;
mod chart;
mod completion;
mod connection_form;
mod design;
mod designer;
mod diagram;
mod editing;
mod editor;
mod filters;
mod find;
mod formatting;
mod grid;
mod highlighter;
mod history;
mod import_wizard;
mod inspector;
mod plan;
mod profiles;
mod profiling;
mod query_tab;
mod rendering;
mod safety;
mod sidebar;
mod structure;
mod value_search;
mod welcome;

use app::Desktop;

// CI machines have the Visual C++ runtime installed, so a startup check cannot catch this.
#[cfg(all(test, windows, target_env = "msvc", not(target_feature = "crt-static")))]
compile_error!("keep `+crt-static` from .cargo/config.toml when setting RUSTFLAGS");

fn main() -> iced::Result {
    rendering::apply();
    iced::application(Desktop::new, Desktop::update, Desktop::view)
        .title(Desktop::title)
        .subscription(Desktop::subscription)
        .theme(Desktop::theme)
        .style(Desktop::style)
        .window(iced::window::Settings {
            exit_on_close_request: false,
            size: iced::Size::new(1240.0, 780.0),
            min_size: Some(iced::Size::new(820.0, 540.0)),
            ..Default::default()
        })
        .antialiasing(true)
        .run()
}
