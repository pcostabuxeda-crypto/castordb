// Hide the console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod connection_form;
mod editor;
mod grid;
mod highlighter;
mod profiles;
mod query_tab;
mod sidebar;

use app::App;

fn main() -> iced::Result {
    iced::application(App::new, App::update, App::view)
        .title(App::title)
        .subscription(App::subscription)
        .theme(App::theme)
        .window_size((1200.0, 720.0))
        .antialiasing(true)
        .run()
}
