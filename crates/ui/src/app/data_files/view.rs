use super::combine::SAMPLED_FILES;
use super::{message, Action, Browser, Field, Message, Scan, SAMPLE, VISIBLE_COLUMNS};
use crate::design::{self as ui, Icon};
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::{button, checkbox, column, container, row, scrollable, space, text, Column, Row};
use iced::{Center, Element, Fill, Font};

pub(super) fn short(value: &str, limit: usize) -> String {
    match value.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &value[..end]),
        None => value.to_owned(),
    }
}

fn table<'a>(rows: Column<'a, Message>) -> Element<'a, Message> {
    container(
        scrollable(rows)
            .direction(Direction::Both {
                vertical: Scrollbar::new().width(6).scroller_width(6),
                horizontal: Scrollbar::new().width(6).scroller_width(6),
            })
            .width(Fill)
            .height(Fill),
    )
    .style(ui::frame(ui::BASE, ui::LINE))
    .padding(1)
    .into()
}

fn label(value: impl Into<String>, width: u32, color: iced::Color) -> Element<'static, Message> {
    let value = value.into();
    let limit = (width as usize).saturating_sub(20) / 8;
    let display = short(&value, limit);
    let cell = container(
        text(display.clone())
            .size(13)
            .color(color)
            .wrapping(text::Wrapping::None),
    )
    .width(width)
    .padding([8, 10])
    .clip(true);
    if value == display {
        cell.into()
    } else {
        iced::widget::tooltip(
            cell,
            text(value).size(12),
            iced::widget::tooltip::Position::FollowCursor,
        )
        .style(ui::frame(ui::RAISED, ui::LINE))
        .padding(7)
        .gap(4)
        .into()
    }
}

fn tab(name: &'static str, selected: bool, columns: bool) -> Element<'static, Message> {
    button(text(name).size(13))
        .padding([7, 12])
        .style(if selected { ui::selected } else { ui::quiet })
        .on_press(message(Action::Columns(columns)))
        .into()
}

impl Browser {
    fn file_list(&self) -> Element<'_, Message> {
        let several = self.paths.len() > 1;
        let mut files = Column::new().spacing(5);
        for (i, path) in self.paths.iter().enumerate() {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let ext = path
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_uppercase();
            let color = match ext.as_str() {
                "PARQUET" | "PQ" => ui::ACCENT,
                "CSV" => ui::BLUE,
                _ => ui::ORANGE,
            };
            let active = match &self.combined {
                Some(combined) => combined.paths.contains(path),
                None => i == self.active,
            };
            files = files.push(
                row![
                    several.then(|| {
                        checkbox(self.marked.contains(path))
                            .size(15)
                            .on_toggle(move |v| message(Action::Mark(i, v)))
                    }),
                    button(
                        column![
                            text(short(&name, 20)).size(13).wrapping(text::Wrapping::None),
                            text(ext).size(10).font(ui::BOLD).color(color),
                        ]
                        .spacing(4)
                    )
                    .width(Fill)
                    .padding(10)
                    .style(if active { ui::selected } else { ui::quiet })
                    .on_press(message(Action::Select(i))),
                    ui::tool(Icon::Close, "Remove from list", message(Action::Remove(i)))
                ]
                .align_y(Center)
                .spacing(4),
            );
        }
        let marked = self.marked.len();
        let combine = several.then(|| {
            column![
                button(
                    text(if marked > 1 {
                        format!("Combine {marked} files")
                    } else {
                        "Combine files".into()
                    })
                    .size(13)
                    .center()
                    .width(Fill)
                )
                .style(ui::secondary)
                .padding(9)
                .width(Fill)
                .on_press_maybe((marked > 1).then_some(message(Action::Combine))),
                checkbox(marked == self.paths.len())
                    .label("Select all")
                    .size(15)
                    .text_size(13)
                    .on_toggle(|v| message(Action::MarkAll(v))),
            ]
            .spacing(14)
        });
        let title = row![
            ui::heading("LOCAL FILES").width(Fill),
            text(self.paths.len()).size(12).color(ui::MUTED)
        ]
        .align_y(Center);
        container(
            column![
                title,
                ui::action(Icon::Plus, "Add files", message(Action::Pick))
                    .style(ui::secondary)
                    .padding(9)
                    .width(Fill),
                combine,
                scrollable(files).height(Fill),
                ui::divider(),
                text(if several {
                    "Tick files of the same format to combine them by column name."
                } else {
                    "Drop Parquet, CSV or JSON files here to preview them without importing."
                })
                .size(12)
                .color(ui::MUTED)
            ]
            .spacing(14),
        )
        .style(ui::surface(ui::PANEL))
        .height(Fill)
        .width(268)
        .padding(16)
        .into()
    }

    fn preview_table(&self) -> Element<'_, Message> {
        let mut header = Row::new().push(label("#", 54, ui::MUTED));
        for field in self.fields.iter().take(VISIBLE_COLUMNS) {
            header = header.push(
                container(
                    column![
                        text(&field.name)
                            .font(ui::BOLD)
                            .size(13)
                            .color(ui::TEXT)
                            .wrapping(text::Wrapping::None),
                        text(&field.data_type)
                            .size(11)
                            .color(ui::ACCENT)
                            .wrapping(text::Wrapping::None)
                    ]
                    .spacing(2),
                )
                .padding([9, 10])
                .width(172)
                .clip(true),
            );
        }
        let mut rows = Column::new().push(container(header.align_y(Center)).style(ui::surface(ui::RAISED)));
        for (i, row) in self.sample.iter().enumerate() {
            let mut cells = Row::new().push(label((i + 1).to_string(), 54, ui::MUTED));
            for value in row {
                let (s, color) = match value {
                    Some(v) => (v.as_str(), ui::TEXT),
                    None => ("NULL", ui::MUTED),
                };
                cells = cells.push(label(s, 172, color));
            }
            rows =
                rows.push(container(cells).style(ui::surface(if i % 2 == 0 { ui::BASE } else { ui::PANEL })));
        }
        table(rows)
    }

    fn column_table(&self) -> Element<'_, Message> {
        let mut heading = Row::new();
        for (name, width) in [
            ("Column", 180),
            ("Type", 122),
            ("Null %", 80),
            ("Est. distinct", 124),
            ("Min", 122),
            ("Max", 122),
            ("Mean", 178),
        ] {
            heading = heading.push(label(name, width, ui::SOFT));
        }
        let mut rows = Column::new().push(container(heading).style(ui::surface(ui::RAISED)));
        for (i, field) in self.fields.iter().enumerate() {
            let Field {
                name,
                data_type,
                selected,
                stats,
            } = field;
            let tick = checkbox(*selected)
                .label(name.as_str())
                .text_size(13)
                .size(15)
                .on_toggle(move |v| message(Action::Toggle(i, v)));
            let mut line = row![
                container(tick).width(180).padding([7, 10]).clip(true),
                label(data_type, 122, ui::ACCENT)
            ]
            .align_y(Center);
            let metrics = if let Some(s) = stats.as_ref().filter(|_| self.pending.is_none()) {
                [s.nulls.as_str(), &s.unique, &s.min, &s.max, &s.mean]
            } else {
                ["—"; 5]
            };
            for (v, w) in metrics.into_iter().zip([80, 124, 122, 122, 178]) {
                line = line.push(label(v, w, ui::SOFT));
            }
            rows =
                rows.push(container(line).style(ui::surface(if i % 2 == 0 { ui::BASE } else { ui::PANEL })));
        }
        table(rows)
    }

    fn details(&self) -> Element<'_, Message> {
        let Some(path) = self.active_path() else {
            return container(
                column![
                    Icon::Folder.draw(44.0, ui::ACCENT),
                    text("Explore a local dataset").size(23).font(ui::BOLD),
                    text("Choose files or drop them here to inspect rows, types and statistics.")
                        .size(14)
                        .color(ui::SOFT),
                    button(text("Choose files").size(14).font(ui::BOLD))
                        .on_press(message(Action::Pick))
                        .style(ui::primary)
                        .padding([10, 16])
                ]
                .spacing(15)
                .align_x(Center),
            )
            .center(Fill)
            .into();
        };
        let (name, location) = match &self.combined {
            Some(combined) => {
                let files: Vec<_> = (0..combined.paths.len()).collect();
                (format!("{} files combined", files.len()), combined.files(&files))
            }
            None => (
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                path.display().to_string(),
            ),
        };
        let title = column![
            text(name).size(22).font(ui::BOLD).wrapping(text::Wrapping::None),
            text(location)
                .size(12)
                .color(ui::MUTED)
                .wrapping(text::Wrapping::None),
        ]
        .spacing(4)
        .width(Fill);
        let activity: Element<'_, Message> = if self.pending.is_some() {
            ui::action(Icon::Stop, "Cancel", message(Action::Stop))
                .style(ui::danger)
                .into()
        } else {
            row![
                ui::tool(Icon::Refresh, "Refresh preview", message(Action::Preview)),
                button(
                    row![
                        Icon::Chart.draw(15.0, ui::ACCENT),
                        text(if self.combined.is_some() {
                            "Analyze all files"
                        } else {
                            "Analyze full file"
                        })
                        .size(13)
                    ]
                    .spacing(8)
                    .align_y(Center)
                )
                .padding([8, 12])
                .style(ui::secondary)
                .on_press_maybe((!self.fields.is_empty()).then_some(message(Action::Analyze)))
            ]
            .spacing(10)
            .align_y(Center)
            .into()
        };
        let mut body = column![row![title, activity].spacing(12).align_y(Center)].spacing(15);
        if let Some(combined) = &self.combined {
            body = body.push(
                checkbox(combined.origin)
                    .label("Add a column with the source file name")
                    .size(15)
                    .text_size(13)
                    .on_toggle_maybe(
                        (self.pending.is_none() && !combined.schemas.is_empty())
                            .then_some(|v| message(Action::Origin(v))),
                    ),
            );
        }
        if !self.differences.is_empty() {
            let lines = self
                .differences
                .iter()
                .fold(Column::new().spacing(4), |lines, line| {
                    lines.push(text(line).size(12).color(ui::SOFT))
                });
            body = body.push(
                container(
                    column![
                        ui::heading("DIFFERENCES BETWEEN FILES"),
                        container(scrollable(lines).width(Fill)).max_height(70)
                    ]
                    .spacing(7),
                )
                .width(Fill)
                .padding(12)
                .style(ui::frame(ui::PANEL, ui::ORANGE)),
            );
        }
        let status = match self.pending {
            Some((_, Scan::Schemas)) => "Comparing columns…".to_owned(),
            Some((_, Scan::Statistics)) => "Analyzing all rows…".to_owned(),
            Some((_, Scan::Preview)) => "Reading preview…".to_owned(),
            None if self.total.is_some() => format!(
                "{} rows  ·  {} columns",
                self.total.unwrap_or_default(),
                self.fields.len()
            ),
            None if self.fields.is_empty() => "Preview unavailable".to_owned(),
            None => format!(
                "{} rows in preview  ·  {} columns",
                self.sample.len(),
                self.fields.len()
            ),
        };
        body = body.push(
            row![
                tab("Preview", !self.columns_view, false),
                tab("Columns & statistics", self.columns_view, true),
                space().width(Fill),
                text(status).size(13).color(ui::SOFT)
            ]
            .spacing(6)
            .align_y(Center),
        );
        let content = if self.fields.is_empty() {
            container(
                text(if self.pending.is_some() {
                    "Reading the file…"
                } else {
                    "Refresh the preview or choose another file."
                })
                .size(14)
                .color(ui::MUTED),
            )
            .center(Fill)
            .into()
        } else if self.columns_view {
            self.column_table()
        } else {
            self.preview_table()
        };
        if self.columns_view {
            let selected = self.fields.iter().filter(|f| f.selected).count();
            body = body.push(
                row![
                    text(format!("{selected} selected")).size(13).color(ui::SOFT),
                    button(text("All").size(12))
                        .on_press(message(Action::All(true)))
                        .style(ui::secondary),
                    button(text("None").size(12))
                        .on_press(message(Action::All(false)))
                        .style(ui::secondary),
                    text("Select columns for your SQL query.")
                        .size(12)
                        .color(ui::MUTED)
                ]
                .align_y(Center)
                .spacing(10),
            );
        }
        body = body.push(content);
        if !self.columns_view {
            let note = if let Some(combined) = &self.combined {
                let files = combined.paths.len().min(SAMPLED_FILES);
                let columns = if self.fields.len() > VISIBLE_COLUMNS {
                    format!(" and {VISIBLE_COLUMNS} columns")
                } else {
                    String::new()
                };
                format!(
                    "Showing up to {} rows{columns} from each of the first {files} files. Choose Analyze all files for statistics across all rows.",
                    SAMPLE.div_ceil(files)
                )
            } else if self.fields.len() > VISIBLE_COLUMNS {
                format!("Preview limited to {SAMPLE} rows and {VISIBLE_COLUMNS} columns. Open Columns & statistics for all columns.")
            } else {
                format!(
                    "Showing up to {SAMPLE} rows. Choose Analyze full file for statistics across all rows."
                )
            };
            body = body.push(text(note).size(12).color(ui::MUTED));
        }
        let query = self.query();
        let sql = query
            .as_deref()
            .map(|q| short(q, 500))
            .unwrap_or_else(|| "Select at least one column to generate SQL.".into());
        let generate = button(text("Open in SQL editor").size(13).font(ui::BOLD))
            .style(ui::primary)
            .padding([10, 15])
            .on_press_maybe((query.is_some() && self.pending.is_none()).then_some(message(Action::Query)));
        body.push(
            container(
                row![
                    column![
                        ui::heading("GENERATED SQL"),
                        scrollable(
                            container(text(sql).font(Font::MONOSPACE).size(12).color(ui::BLUE))
                                .width(Fill)
                                .padding([0, 10])
                        )
                        .width(Fill)
                        .height(66)
                    ]
                    .width(Fill)
                    .spacing(7),
                    generate
                ]
                .align_y(Center)
                .spacing(16),
            )
            .width(Fill)
            .padding(13)
            .style(ui::frame(ui::PANEL, ui::LINE)),
        )
        .into()
    }

    pub(in crate::app) fn view(&self) -> Element<'_, Message> {
        let header = container(
            row![
                Icon::Folder.draw(20.0, ui::ACCENT),
                text("Data files").size(17).font(ui::BOLD),
                text("DuckDB").size(13).color(ui::ACCENT).width(Fill),
                ui::action(Icon::Close, "Close", message(Action::Close))
            ]
            .spacing(12)
            .align_y(Center),
        )
        .style(ui::surface(ui::PANEL))
        .width(Fill)
        .padding([12, 18]);
        let mut body = Column::new().spacing(12);
        if let Some(error) = &self.error {
            body = body.push(scrollable(text(short(error, 1200)).size(13).color(ui::RED)).height(64));
        }
        body = body.push(self.details());
        column![
            header,
            ui::divider(),
            row![
                self.file_list(),
                container(space())
                    .width(1)
                    .height(Fill)
                    .style(ui::surface(ui::LINE)),
                container(body).padding(20).width(Fill).height(Fill)
            ]
            .height(Fill)
        ]
        .into()
    }
}
