//! Explorer section with the functions and procedures of the database.
use crate::app::Message;
use crate::design::{self as ui, Icon};
use castordb_core::routines::Routine;
use iced::widget::{button, container, row, text, Column};
use iced::{Center, Element, Fill, Padding};

#[derive(Clone, Debug)]
pub enum Action {
    /// Shows or hides the list. It is read when it opens.
    Toggle,
    Open(Routine),
}

/// The open list and the request that fills it.
pub struct List {
    pub id: u64,
    pub result: Option<Result<Vec<Routine>, String>>,
}

/// The section, with the routines whose name has `filter`.
pub fn view<'a>(list: Option<&'a List>, filter: &str) -> Element<'a, Message> {
    let arrow = if list.is_some() { Icon::Down } else { Icon::Right };
    let mut head = row![
        arrow.draw(15.0, ui::MUTED),
        Icon::Code.draw(16.0, ui::ACCENT),
        text("Functions and procedures").size(13).width(Fill)
    ]
    .spacing(9)
    .align_y(Center);
    let mut body = Column::new().spacing(1);
    let note = |message| text(message).size(12).color(ui::MUTED);
    match list.map(|list| &list.result) {
        None => {}
        Some(None) => body = body.push(note("loading…")),
        Some(Some(Err(error))) => body = body.push(text(error).size(12).color(ui::RED)),
        Some(Some(Ok(routines))) => {
            head = head.push(text(routines.len()).size(12).color(ui::MUTED));
            let query = filter.trim().to_lowercase();
            let mut found = routines
                .iter()
                .filter(|routine| routine.display_name().to_lowercase().contains(&query))
                .peekable();
            if found.peek().is_none() {
                body = body.push(note(if routines.is_empty() {
                    "None in this database"
                } else {
                    "No matching functions or procedures"
                }));
            }
            for routine in found {
                body = body.push(
                    button(
                        row![
                            text(routine.display_name()).size(13).width(Fill),
                            text(&routine.kind).size(11).color(ui::MUTED)
                        ]
                        .spacing(6)
                        .align_y(Center),
                    )
                    .style(ui::quiet)
                    .padding([5, 6])
                    .width(Fill)
                    .on_press(Message::Routines(Action::Open(routine.clone()))),
                );
            }
        }
    }
    let head = button(head)
        .style(ui::quiet)
        .padding([6, 3])
        .width(Fill)
        .on_press(Message::Routines(Action::Toggle));
    let mut section = Column::new().push(head);
    if list.is_some() {
        section = section.push(container(body).width(Fill).padding(Padding {
            left: 26.0,
            bottom: 6.0,
            ..Padding::ZERO
        }));
    }
    section.into()
}
