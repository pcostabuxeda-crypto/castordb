//! Right-click menu for result cells, row numbers and column headers.

use iced::widget::{button, column, container, mouse_area, row, space, text, Column};
use iced::{Center, Element, Fill, Padding, Point, Size};

use super::{pointer, GridAction, MenuTarget, ResultGrid};
use crate::app::Message;
use crate::design::{self as ui, Icon};
use crate::diagram::label;
use crate::grid::CopyFormat;

const WIDTH: f32 = 372.0;
const ITEM_HEIGHT: f32 = 28.0;
const SECTION_HEIGHT: f32 = 25.0;
const PADDING: f32 = 6.0;
/// Hidden columns listed by name; the rest come back with "Show all".
const HIDDEN_LISTED: usize = 6;

enum Entry {
    Item {
        icon: Icon,
        label: String,
        hint: String,
        /// `None` disables the entry.
        message: Option<Message>,
    },
    Section(&'static str),
    /// "Copy selection as" or "Copy row as" with one button per format.
    Formats(&'static str, fn(CopyFormat) -> Message),
    Rule,
}

fn item(icon: Icon, label: impl Into<String>, message: Message) -> Entry {
    Entry::Item {
        icon,
        label: label.into(),
        hint: String::new(),
        message: Some(message),
    }
}

fn entries(grid: &ResultGrid, target: MenuTarget) -> Vec<Entry> {
    let mut entries = Vec::new();
    let column = match target {
        MenuTarget::Header(column) | MenuTarget::Cell { column, .. } => Some(column),
        MenuTarget::Row(_) => None,
    };
    if !matches!(target, MenuTarget::Header(_)) {
        let cells = grid.selected_cell_count();
        entries.push(Entry::Item {
            icon: Icon::Copy,
            label: if cells > 1 {
                format!("Copy {cells} cells")
            } else {
                "Copy".into()
            },
            hint: "Ctrl+C".into(),
            message: Some(Message::CopyCell),
        });
        entries.push(item(
            Icon::Table,
            "Copy with headers",
            GridAction::Copy { headers: true }.into(),
        ));
        entries.push(Entry::Formats("Copy selection as", Message::CopySelectionAs));
        entries.push(Entry::Formats("Copy row as", Message::CopyRowAs));
        entries.push(Entry::Rule);
        entries.push(item(Icon::Inspect, "Inspect", Message::OpenInspector));
        for reference in grid.references() {
            let null = reference.is_null();
            entries.push(Entry::Item {
                icon: Icon::Diagram,
                label: if null {
                    "No referenced row (NULL)"
                } else {
                    "Open referenced row"
                }
                .into(),
                hint: label(&reference.table.display_name(), 20),
                message: (!null).then(|| GridAction::Follow(reference.clone()).into()),
            });
        }
        if column.is_some() {
            entries.push(item(Icon::Chart, "Profile column", GridAction::Profile.into()));
        }
    }
    if let Some(column) = column {
        if !matches!(target, MenuTarget::Header(_)) {
            entries.push(Entry::Rule);
        }
        let name = grid.columns.get(column).map_or("", |meta| meta.name.as_str());
        let pinned = grid.layout.is_pinned(column);
        entries.push(item(
            Icon::Key,
            if pinned { "Unpin column" } else { "Pin column" },
            GridAction::Pin(column, !pinned).into(),
        ));
        if grid.layout.display().len() > 1 {
            entries.push(item(
                Icon::Close,
                format!("Hide {name}"),
                GridAction::Hide(column).into(),
            ));
        }
    }
    let hidden: Vec<usize> = grid.layout.hidden().collect();
    if !hidden.is_empty() {
        entries.push(Entry::Section("HIDDEN COLUMNS"));
        for &column in hidden.iter().take(HIDDEN_LISTED) {
            let name = grid.columns.get(column).map_or("", |meta| meta.name.as_str());
            entries.push(item(
                Icon::View,
                format!("Show {name}"),
                GridAction::Show(column).into(),
            ));
        }
        if hidden.len() > 1 {
            entries.push(item(
                Icon::Columns,
                format!("Show all {} hidden", hidden.len()),
                GridAction::ShowAll.into(),
            ));
        }
    }
    entries.push(Entry::Rule);
    entries.push(item(
        Icon::Refresh,
        "Restore original layout",
        GridAction::ResetLayout.into(),
    ));
    entries
}

fn height(entries: &[Entry]) -> f32 {
    PADDING * 2.0
        + entries
            .iter()
            .map(|entry| match entry {
                Entry::Item { .. } | Entry::Formats(..) => ITEM_HEIGHT,
                Entry::Section(_) => SECTION_HEIGHT,
                Entry::Rule => 9.0,
            })
            .sum::<f32>()
}

/// The menu layer over the whole grid: clicking or scrolling outside closes it.
pub fn view(grid: &ResultGrid, target: MenuTarget, at: Point, bounds: Size) -> Element<'static, Message> {
    let entries = entries(grid, target);
    let size = Size::new(WIDTH, height(&entries));
    let at = pointer::place(at, size, bounds);
    let mut list = Column::new();
    for entry in entries {
        let entry: Element<'static, Message> = match entry {
            Entry::Item {
                icon,
                label,
                hint,
                message,
            } => button(
                row![
                    icon.draw(14.0, ui::MUTED),
                    text(label)
                        .size(13)
                        .wrapping(iced::widget::text::Wrapping::None)
                        .width(Fill),
                    text(hint)
                        .size(11)
                        .color(ui::MUTED)
                        .wrapping(iced::widget::text::Wrapping::None),
                ]
                .spacing(9)
                .align_y(Center),
            )
            .width(Fill)
            .height(ITEM_HEIGHT)
            .padding([0, 10])
            .style(ui::quiet)
            .on_press_maybe(message.map(|message| GridAction::Choose(Box::new(message)).into()))
            .into(),

            Entry::Section(label) => container(ui::heading(label))
                .height(SECTION_HEIGHT)
                .padding(Padding {
                    left: 10.0,
                    top: 9.0,
                    ..Padding::ZERO
                })
                .into(),
            Entry::Formats(label, message) => CopyFormat::ALL
                .iter()
                .fold(
                    row![
                        Icon::Code.draw(14.0, ui::MUTED),
                        text(label)
                            .size(13)
                            .color(ui::SOFT)
                            .wrapping(iced::widget::text::Wrapping::None)
                            .width(Fill)
                    ]
                    .spacing(9),
                    |line, &format| {
                        line.push(
                            button(text(format.to_string()).size(11))
                                .padding([3, 6])
                                .style(|theme, status| {
                                    let mut style = ui::secondary(theme, status);
                                    if status == button::Status::Active {
                                        style.background = Some(ui::BASE.into());
                                    }
                                    style.border = iced::Border {
                                        color: ui::LINE.get(),
                                        width: 1.0,
                                        radius: 4.0.into(),
                                    };
                                    style
                                })
                                .on_press(GridAction::Choose(Box::new(message(format))).into()),
                        )
                    },
                )
                .spacing(5)
                .height(ITEM_HEIGHT)
                .padding([0, 10])
                .align_y(Center)
                .into(),
            Entry::Rule => container(ui::divider()).padding([4, 4]).into(),
        };
        list = list.push(entry);
    }
    let menu = container(list)
        .width(WIDTH)
        .padding(PADDING)
        // No shadow: tiny-skia redraws all of it on every hover, so it turns black.
        .style(ui::frame(ui::RAISED, ui::LINE));
    let close = || Message::Grid(GridAction::CloseMenu);
    mouse_area(
        container(column![space().height(at.y), row![space().width(at.x), menu]])
            .width(Fill)
            .height(Fill),
    )
    .on_press(close())
    .on_right_press(close())
    .on_scroll(move |_| close())
    .into()
}
