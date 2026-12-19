use iced::keyboard::{key::Named, Key};
use iced::widget::text::Wrapping;
use iced::widget::text_editor::{KeyPress, Status};
use iced::widget::{button, column, container, responsive, row, stack, text, Column};
use iced::{Center, Element, Fill, Font, Padding};

use super::{Action, Kind, Menu};
use crate::app::Message;
use crate::design::{self as ui, Icon};

const VISIBLE: usize = 6;

pub fn shortcut(key: &KeyPress, menu: Option<&Menu>) -> Option<Action> {
    if !matches!(key.status, Status::Focused { .. }) {
        return None;
    }
    if key.modifiers.control() && matches!(key.key.as_ref(), Key::Named(Named::Space) | Key::Character(" ")) {
        return Some(Action::Open);
    }
    let menu = menu?;
    if !key.modifiers.is_empty() {
        return None;
    }
    match key.key.as_ref() {
        Key::Named(Named::Escape) => Some(Action::Dismiss),
        Key::Named(Named::ArrowDown) if menu.has_items() => Some(Action::Next),
        Key::Named(Named::ArrowUp) if menu.has_items() => Some(Action::Previous),
        Key::Named(Named::Tab | Named::Enter) if menu.has_items() => Some(Action::Accept(None)),
        _ => None,
    }
}

pub fn overlay<'a>(content: Element<'a, Message>, menu: Option<&'a Menu>) -> Element<'a, Message> {
    // Keep the editor mounted while results arrive or the menu is dismissed.
    let mut layers = stack![content];
    if let Some(menu) = menu {
        layers = layers.push(responsive(move |size| {
            let width = 366.0_f32.min(size.width - 16.0);
            let left = (18.0 + menu.x as f32 * 9.0).min(size.width - width - 8.0);
            let height = 40.0 + menu.items.len().clamp(1, VISIBLE) as f32 * 28.0;
            let top = (62.0 + (menu.replace.position.line + 1) as f32 * 23.25)
                .min(size.height - height - 8.0)
                .max(0.0);
            container(menu.panel())
                .padding(Padding {
                    left,
                    top,
                    ..Padding::default()
                })
                .width(width + left)
                .into()
        }));
    }
    layers.into()
}

impl Menu {
    fn panel(&self) -> Element<'_, Message> {
        let start = (self.selected + 1).saturating_sub(VISIBLE);
        let mut list = Column::new().width(Fill);
        for (i, item) in self.items.iter().enumerate().skip(start).take(VISIBLE) {
            let (icon, color) = match item.kind {
                Kind::Table => (Icon::Table, ui::ACCENT),
                Kind::Column => (Icon::Columns, ui::BLUE),
                Kind::Function => (Icon::Function, ui::ORANGE),
                Kind::Keyword => (Icon::Code, iced::color!(0xc9aedc)),
                Kind::Type => (Icon::Database, ui::SOFT),
            };
            let label = if item.kind == Kind::Function {
                format!("{}()", item.label)
            } else {
                item.label.clone()
            };
            let line = row![
                icon.draw(15.0, color),
                container(
                    text(label)
                        .wrapping(Wrapping::None)
                        .size(13)
                        .font(Font::MONOSPACE)
                )
                .width(iced::Length::FillPortion(3))
                .clip(true),
                container(
                    text(&item.detail)
                        .size(12)
                        .color(ui::MUTED)
                        .wrapping(Wrapping::None)
                )
                .width(iced::Length::FillPortion(2))
                .align_x(iced::alignment::Horizontal::Right)
                .clip(true)
            ]
            .align_y(Center)
            .spacing(9);
            list = list.push(
                button(line)
                    .height(28)
                    .width(Fill)
                    .padding([5, 8])
                    .style(if i == self.selected {
                        ui::selected
                    } else {
                        ui::quiet
                    })
                    .on_press(Message::Complete(Action::Accept(Some(i)))),
            );
        }
        let footer = if self.items.is_empty() {
            let hint = if self.pending.is_empty() {
                "No suggestions"
            } else {
                "Loading columns…"
            };
            list = list.push(
                container(text(hint).size(13).color(ui::SOFT))
                    .height(28)
                    .padding(5),
            );
            String::from("Esc to close")
        } else {
            format!(
                "{} / {}      ↑ ↓   Navigate      Tab   Insert      Esc   Close",
                self.selected + 1,
                self.items.len()
            )
        };
        container(column![
            list,
            ui::divider(),
            container(text(footer).size(11).color(ui::MUTED)).padding([5, 8])
        ])
        .padding(5)
        .width(Fill)
        .style(ui::frame(ui::PANEL, ui::LINE))
        .into()
    }
}
