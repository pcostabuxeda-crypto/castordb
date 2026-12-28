use super::{msg, Action, Draft, Library, Message, NAME, SEARCH};
use crate::{
    design::{self as ui, Icon},
    highlighter,
};
use iced::widget::{
    button, column, container, row, scrollable, space, text, text_editor, text_input, Column,
};
use iced::{Center, Element, Fill, Font};

impl Library {
    pub(in crate::app) fn view(&self) -> Element<'_, Message> {
        let header = row![
            Icon::Code.draw(21., ui::ACCENT),
            text("SQL snippets").font(ui::BOLD).size(18),
            text(if cfg!(target_os = "macos") {
                "Cmd+Shift+K"
            } else {
                "Ctrl+Shift+K"
            })
            .color(ui::MUTED)
            .size(12),
            space().width(Fill),
            self.busy.then(|| text("Working…").size(13).color(ui::MUTED)),
            (self.draft.is_none() && self.load_error.is_none()).then(|| row![
                ui::action(Icon::Upload, "Import JSON", msg(Action::Import)),
                ui::action(Icon::Download, "Export JSON", msg(Action::Export))
                    .on_press_maybe((!self.items.is_empty()).then_some(msg(Action::Export))),
            ]
            .spacing(6)),
            ui::action(Icon::Close, "Close", msg(Action::Close)),
        ]
        .align_y(Center)
        .spacing(12);
        let body: Element<'_, _> = if let Some(draft) = &self.draft {
            draft.view()
        } else {
            let preview = self.preview_sql();
            let ready = preview.is_some() && self.filled() && !self.deleting;
            row![
                self.list(ready),
                container(space())
                    .width(1)
                    .height(Fill)
                    .style(ui::surface(ui::LINE)),
                self.preview(preview, ready)
            ]
            .into()
        };
        let alert = self.load_error.as_ref().or(self.error.as_ref());
        column![
            container(header).padding([12, 18]).style(ui::surface(ui::PANEL)),
            ui::divider(),
            alert.or(self.notice.as_ref()).map(|note| container(
                text(note)
                    .size(13)
                    .color(if alert.is_some() { ui::ORANGE } else { ui::ACCENT })
            )
            .padding([8, 18])),
            body,
        ]
        .height(Fill)
        .into()
    }

    fn list(&self, ready: bool) -> Element<'_, Message> {
        let mut list = Column::new().spacing(5);
        let mut previous = None;
        for (index, item) in self.matches() {
            let example = index >= self.items.len();
            let folder = if example {
                "Examples"
            } else if item.folder.is_empty() {
                "My snippets"
            } else {
                &item.folder
            };
            if previous != Some((example, folder)) {
                list = list.push(
                    container(
                        row![
                            Icon::Folder.draw(15., ui::MUTED),
                            text(folder).font(ui::BOLD).size(12).color(ui::MUTED)
                        ]
                        .spacing(7)
                        .align_y(Center),
                    )
                    .padding([7, 5]),
                );
                previous = Some((example, folder));
            }
            let active = self.selected == Some(index);
            list = list.push(
                button(
                    column![
                        text(&item.name).size(14),
                        example.then(|| text(&item.folder).size(12).color(if active {
                            ui::ACCENT
                        } else {
                            ui::MUTED
                        })),
                    ]
                    .spacing(4),
                )
                .padding([9, 12])
                .width(Fill)
                .style(if active { ui::selected } else { ui::quiet })
                .on_press(msg(Action::Select(index))),
            );
        }
        let search = text_input("Search name, folder or SQL", &self.search)
            .id(SEARCH)
            .padding(10)
            .size(13)
            .style(ui::input)
            .on_input(|s| msg(Action::Search(s)))
            .on_submit_maybe(ready.then_some(msg(Action::Insert)));
        container(
            column![
                search,
                (self.load_error.is_none()).then(|| row![
                    ui::action(Icon::Plus, "New", msg(Action::New)).style(ui::secondary),
                    (!self.new_tab).then(|| ui::action(Icon::Copy, "From editor", msg(Action::FromEditor))),
                ]
                .spacing(8)),
                scrollable(list).height(Fill),
            ]
            .spacing(12),
        )
        .width(286)
        .height(Fill)
        .padding(16)
        .style(ui::surface(ui::PANEL))
        .into()
    }

    fn preview(&self, preview: Option<String>, ready: bool) -> Element<'_, Message> {
        let Some(item) = self.current() else {
            return container(
                text(if self.busy {
                    "Loading library…"
                } else {
                    "No matching snippets"
                })
                .color(ui::MUTED),
            )
            .center(Fill)
            .into();
        };
        let example = self.selected.is_some_and(|i| i >= self.items.len());
        let writable = self.load_error.is_none();
        let mut details = column![
            row![
                text(&item.name).size(22).font(ui::BOLD).width(Fill),
                (writable && !example).then(|| ui::action(Icon::Edit, "Edit", msg(Action::Edit))),
                writable.then(|| ui::action(
                    Icon::Copy,
                    if example { "Save a copy" } else { "Duplicate" },
                    msg(Action::Duplicate)
                )),
                (writable && !example).then(|| ui::tool(Icon::Trash, "Delete snippet", msg(Action::Delete))),
            ]
            .align_y(Center)
            .spacing(6),
            (!item.description.is_empty()).then(|| text(&item.description).size(14).color(ui::SOFT)),
            ui::divider(),
        ]
        .spacing(16);
        if !self.values.is_empty() {
            details = details.push(ui::heading("VARIABLES"));
            for (i, (name, value)) in self.values.iter().enumerate() {
                details = details.push(
                    row![
                        text(name)
                            .font(Font::MONOSPACE)
                            .size(13)
                            .color(ui::ACCENT)
                            .width(140),
                        text_input("SQL fragment", value)
                            .padding(9)
                            .size(14)
                            .style(ui::input)
                            .on_input(move |s| msg(Action::Value(i, s)))
                            .on_submit_maybe(ready.then_some(msg(Action::Insert))),
                    ]
                    .spacing(10)
                    .align_y(Center),
                );
            }
            details = details.push(
                text("Values are inserted as written. Include any SQL quotes you need.")
                    .size(13)
                    .color(ui::MUTED),
            );
        }
        details = details.push(ui::heading("SQL PREVIEW")).push(
            container(
                text(preview.unwrap_or_else(|| "SQL exceeds 64 KiB.".into()))
                    .font(Font::MONOSPACE)
                    .size(15)
                    .color(ui::BLUE)
                    .line_height(text::LineHeight::Relative(1.6)),
            )
            .width(Fill)
            .padding(18)
            .style(ui::frame(ui::PANEL, ui::LINE)),
        );
        let actions = if self.deleting {
            row![
                text("Delete this snippet?")
                    .width(Fill)
                    .size(14)
                    .color(ui::ORANGE),
                ui::action(Icon::Close, "Cancel", msg(Action::Cancel)),
                button("Delete")
                    .style(ui::danger)
                    .on_press(msg(Action::ConfirmDelete))
            ]
        } else {
            row![
                text("Review the SQL before running it.")
                    .size(13)
                    .color(ui::MUTED)
                    .width(Fill),
                button(
                    text(if self.new_tab {
                        "Insert in new tab"
                    } else {
                        "Insert into editor"
                    })
                    .size(14)
                )
                .style(ui::primary)
                .padding([10, 16])
                .on_press_maybe(ready.then_some(msg(Action::Insert)))
            ]
        };
        container(
            column![
                scrollable(container(details).padding([0, 10])).height(Fill),
                ui::divider(),
                actions.align_y(Center).spacing(12)
            ]
            .spacing(18),
        )
        .height(Fill)
        .width(Fill)
        .padding(22)
        .into()
    }
}

impl Draft {
    fn view(&self) -> Element<'_, Message> {
        let input = |placeholder: &str, value: &str, action: fn(String) -> Action| {
            text_input(placeholder, value)
                .style(ui::input)
                .padding(10)
                .size(14)
                .on_input(move |s| msg(action(s)))
        };
        let form = column![
            text(if self.index.is_some() {
                "Edit snippet"
            } else {
                "New snippet"
            })
            .font(ui::BOLD)
            .size(21),
            row![
                column![
                    ui::heading("NAME"),
                    input("Snippet name", &self.item.name, Action::Name).id(NAME)
                ]
                .spacing(6),
                column![
                    ui::heading("FOLDER"),
                    input("My snippets", &self.item.folder, Action::Folder)
                ]
                .spacing(6),
            ]
            .spacing(16),
            input(
                "Description (optional)",
                &self.item.description,
                Action::Description
            ),
            row![
                ui::heading("SQL"),
                text("Use {{name}} for a reusable variable.")
                    .size(13)
                    .color(ui::SOFT)
            ]
            .spacing(14),
            ui::whole_rows(14, 15.0 * 1.3, |padding| text_editor(&self.editor)
                .height(Fill)
                .padding(padding)
                .size(15)
                .font(Font::MONOSPACE)
                .placeholder("SELECT * FROM {{table}};")
                .on_action(|a| msg(Action::Sql(a)))
                .highlight_with::<highlighter::SqlHighlighter>(Default::default(), highlighter::format)
                .into()),
            row![
                text("Saved locally in plain text. Keep credentials out of snippets.")
                    .size(13)
                    .color(ui::MUTED)
                    .width(Fill),
                button("Discard")
                    .padding([9, 14])
                    .style(ui::quiet)
                    .on_press(msg(Action::Cancel)),
                button("Save snippet")
                    .padding([9, 14])
                    .style(ui::primary)
                    .on_press(msg(Action::Save))
            ]
            .spacing(10)
            .align_y(Center),
        ]
        .spacing(16);
        container(container(form).max_width(950))
            .center_x(Fill)
            .height(Fill)
            .padding(24)
            .into()
    }
}
