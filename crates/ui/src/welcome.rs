//! The home tab stays available alongside open SQL tabs.
use iced::widget::{button, column, container, row, scrollable, space, svg, text};
use iced::{Center, Element, Fill};

use crate::app::Message;
use crate::design::{self as ui, Icon};

fn shortcut<'a>(
    icon: Icon,
    color: ui::Tone,
    label: &'a str,
    hint: &'a str,
    action: Option<Message>,
) -> Element<'a, Message> {
    button(
        row![
            icon.draw(19.0, color),
            text(label).size(15).width(Fill),
            text(hint).size(12).color(ui::MUTED),
            Icon::Right.draw(14.0, ui::MUTED),
        ]
        .spacing(14)
        .align_y(Center),
    )
    .width(Fill)
    .padding([11, 12])
    .style(ui::quiet)
    .on_press_maybe(action)
    .into()
}

pub fn view(busy: bool, session_enabled: Option<bool>) -> Element<'static, Message> {
    let banner = svg(svg::Handle::from_memory(
        include_bytes!("../assets/river.svg").as_slice(),
    ))
    .width(Fill)
    .height(132);
    let shortcuts = column![
        shortcut(
            Icon::Folder,
            ui::BLUE,
            "Open SQLite or DuckDB file",
            "or drop a file here",
            (!busy).then_some(Message::OpenFile)
        ),
        shortcut(
            Icon::Database,
            ui::ACCENT,
            "Start DuckDB in memory",
            "Temporary session for Parquet, CSV and JSON",
            (!busy).then_some(Message::DuckDbMemory)
        ),
        shortcut(
            Icon::Database,
            ui::ACCENT,
            "Connect to PostgreSQL",
            "Connection settings",
            (!busy).then_some(Message::NewPostgres)
        ),
        shortcut(
            Icon::Database,
            ui::ORANGE,
            "Connect to MySQL",
            "MySQL or MariaDB",
            (!busy).then_some(Message::NewMySql)
        ),
        shortcut(
            Icon::Database,
            ui::BLUE,
            "Connect to SQL Server",
            "SQL Server or Azure SQL",
            (!busy).then_some(Message::NewSqlServer)
        ),
        shortcut(
            Icon::Database,
            ui::ORANGE,
            "Connect to ClickHouse",
            "HTTP interface, ports 8123 or 8443",
            (!busy).then_some(Message::NewClickHouse)
        ),
        shortcut(
            Icon::Database,
            ui::PURPLE,
            "Connect to Oracle",
            "Oracle Database 12.2 or later",
            (!busy).then_some(Message::NewOracle)
        ),
        shortcut(
            Icon::Database,
            ui::BLUE,
            "Connect to Turso",
            "Turso and libSQL databases",
            (!busy).then_some(Message::NewLibSql)
        ),
        shortcut(
            Icon::Edit,
            ui::ORANGE,
            "Open SQL file",
            if cfg!(target_os = "macos") {
                "Cmd + O"
            } else {
                "Ctrl + O"
            },
            Some(Message::OpenSqlFile)
        ),
        shortcut(
            Icon::Code,
            ui::SOFT,
            "New SQL query",
            if cfg!(target_os = "macos") {
                "Cmd + T"
            } else {
                "Ctrl + T"
            },
            Some(Message::NewTab)
        ),
    ]
    .spacing(2);
    let sample = button(
        row![
            ui::logo(36.0),
            column![
                text("Open sample SQLite DB")
                    .size(14)
                    .font(ui::BOLD)
                    .color(ui::TEXT),
                text("Explore a shop with 810,500 rows").size(12).color(ui::SOFT)
            ]
            .spacing(3)
            .width(Fill),
            Icon::Right.draw(18.0, ui::ACCENT),
        ]
        .align_y(Center)
        .spacing(13),
    )
    .style(ui::selected)
    .padding([13, 16])
    .width(Fill)
    .on_press_maybe((!busy).then_some(Message::OpenSample));
    let themes = [
        (ui::Appearance::Dark, "Dark"),
        (ui::Appearance::Light, "Light"),
        (ui::Appearance::System, "System"),
    ]
    .into_iter()
    .fold(
        row![text("Theme").size(14)].spacing(6).align_y(Center),
        |themes, (appearance, label)| {
            let style = if appearance == ui::appearance() {
                ui::selected
            } else {
                ui::quiet
            };
            themes.push(
                button(text(label).size(13))
                    .padding([5, 10])
                    .style(style)
                    .on_press(Message::SetTheme(appearance)),
            )
        },
    );
    let zoom = |label, change| {
        button(text(label).size(13))
            .padding([5, 10])
            .style(ui::quiet)
            .on_press(Message::Zoom(change))
    };
    let look = row![
        themes,
        space().width(Fill),
        text("Zoom").size(14),
        zoom("−".to_string(), ui::Zoom::Out),
        zoom(format!("{}%", ui::zoom()), ui::Zoom::Reset),
        zoom("+".to_string(), ui::Zoom::In),
    ]
    .spacing(6)
    .align_y(Center);
    let content = column![
        banner,
        row![
            text("Welcome to CastorDB").size(28).font(ui::BOLD),
            space().width(Fill),
            text(concat!("v", env!("CARGO_PKG_VERSION")))
                .size(12)
                .color(ui::MUTED)
        ]
        .align_y(Center),
        shortcuts,
        sample,
        look,
    ]
    .spacing(15)
    .extend(session_enabled.into_iter().map(|enabled| {
        column![
            iced::widget::checkbox(enabled)
                .label("Restore SQL tabs and drafts on startup")
                .size(16)
                .text_size(14)
                .on_toggle(Message::SetSession),
            text(if enabled {
                "Encrypted on this device. Turn off to delete the recovery copy."
            } else {
                "Encrypt drafts locally using the OS keychain. Connections stay closed."
            })
            .size(12)
            .color(ui::MUTED),
        ]
        .spacing(5)
        .into()
    }));
    let center = container(container(content).width(Fill).max_width(620))
        .padding(28)
        .center_x(Fill);
    container(scrollable(center).width(Fill)).center_y(Fill).into()
}
