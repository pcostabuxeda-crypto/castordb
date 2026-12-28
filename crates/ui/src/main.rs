// Hide the console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod activity;
mod app;
mod backup;
mod chart;
mod cli;
mod completion;
mod connection_form;
mod design;
mod designer;
mod diagram;
mod editing;
mod editor;
mod filters;
mod find;
mod focus;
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
mod routines;
mod safety;
mod sidebar;
mod sizes;
mod structure;
mod test_data;
mod value_search;
mod welcome;

use app::Desktop;

// CI machines have the Visual C++ runtime installed, so a startup check cannot catch this.
#[cfg(all(test, windows, target_env = "msvc", not(target_feature = "crt-static")))]
compile_error!("keep `+crt-static` from .cargo/config.toml when setting RUSTFLAGS");

fn main() -> Result<std::process::ExitCode, iced::Error> {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == "export") {
        return Ok(cli::run(args));
    }
    rendering::apply();
    // Iced scales these sizes too. Only the contents zoom, so that the window fits the screen.
    let size = |width: f32, height: f32| {
        let zoom = f32::from(design::zoom()) / 100.0;
        iced::Size::new(width / zoom, height / zoom)
    };
    iced::application(Desktop::new, Desktop::update, Desktop::view)
        .title(Desktop::title)
        .subscription(Desktop::subscription)
        .theme(Desktop::theme)
        .style(Desktop::style)
        .scale_factor(|_| f32::from(design::zoom()) / 100.0)
        .window(iced::window::Settings {
            exit_on_close_request: false,
            size: size(1240.0, 780.0),
            min_size: Some(size(820.0, 540.0)),
            ..Default::default()
        })
        .antialiasing(true)
        .run()?;
    Ok(std::process::ExitCode::SUCCESS)
}
