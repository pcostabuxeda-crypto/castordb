// Hide the console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod chart;
mod completion;
mod connection_form;
mod design;
mod diagram;
mod editing;
mod editor;
mod filters;
mod grid;
mod highlighter;
mod history;
mod import_wizard;
mod inspector;
mod profiles;
mod query_tab;
mod sidebar;
mod welcome;

use app::App;

fn main() -> iced::Result {
    iced::application(App::new, App::update, App::view)
        .title(App::title)
        .subscription(App::subscription)
        .theme(App::theme)
        .window(iced::window::Settings {
            exit_on_close_request: false,
            size: iced::Size::new(1240.0, 780.0),
            min_size: Some(iced::Size::new(820.0, 540.0)),
            ..Default::default()
        })
        .antialiasing(true)
        .run()
}
