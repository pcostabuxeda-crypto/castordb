use super::data::Script;
pub(super) use super::label;
use super::{summarize, Action, Command, Comparison, Counts, Difference, Export, Kind, Source, State, Tab};
use crate::design::{self as ui, Icon};
use iced::widget::{
    button, column, container, pick_list, row, scrollable, space, text, text_input, Column, Row,
};
use iced::{Center, Element, Fill, Length, Padding};
use std::sync::atomic::Ordering;

pub(super) fn cmd(command: Command) -> Action {
    Action::Compare(command)
}

pub(super) fn color(kind: Kind) -> ui::Tone {
    match kind {
        Kind::Added => ui::ACCENT,
        Kind::Removed => ui::RED,
        Kind::Changed => ui::ORANGE,
    }
}

pub(super) fn control(
    icon: Icon,
    title: &'static str,
    action: Command,
) -> iced::widget::Button<'static, Action> {
    button(
        row![icon.draw(16.0, ui::SOFT), text(title).size(13)]
            .spacing(7)
            .align_y(Center),
    )
    .padding([7, 10])
    .style(ui::secondary)
    .on_press(cmd(action))
}

pub(super) fn divider() -> Element<'static, Action> {
    container(space())
        .width(Fill)
        .height(1)
        .style(ui::surface(ui::LINE))
        .into()
}

pub(super) fn info(message: &str, color: ui::Tone) -> Element<'_, Action> {
    container(text(message).size(15).color(color).center())
        .padding(24)
        .center(Fill)
        .into()
}

impl Comparison {
    fn export(&self, title: &'static str, export: Export) -> iced::widget::Button<'static, Action> {
        let ready = matches!(self.state, State::Ready(_)) && !self.saving;
        control(Icon::Download, title, Command::Export(export))
            .on_press_maybe(ready.then_some(cmd(Command::Export(export))))
    }

    pub(in super::super) fn view(&self, sources: Vec<Source>) -> Element<'_, Action> {
        let schemas = self.tab == Tab::Schemas;
        let copy = self.tab == Tab::Copy;
        let tab = |title: &'static str, tab: Tab| {
            button(text(title).size(13))
                .style(if self.tab == tab { ui::selected } else { ui::quiet })
                .padding([7, 12])
                .on_press(cmd(Command::Show(tab)))
        };
        let title = row![
            Icon::Columns.draw(21.0, ui::ACCENT),
            text("Compare").font(ui::BOLD).size(19),
            tab("Schemas", Tab::Schemas),
            tab("Rows", Tab::Rows),
            tab("Copy tables", Tab::Copy),
            (!copy).then(|| container(text("Read only").color(ui::ACCENT).size(12))
                .style(ui::frame(ui::TINT, ui::TINT))
                .padding([4, 8])),
            space().width(Fill),
            control(Icon::Refresh, "Refresh", Command::Refresh),
            schemas.then(|| self.export("Export JSON", Export::Json)),
            schemas.then(|| self.export("Export Markdown", Export::Markdown)),
            control(Icon::Close, "Close", Command::Close).style(ui::quiet)
        ]
        .spacing(10)
        .align_y(Center);
        let source = |side: usize, title: &'static str| {
            column![
                ui::heading(title),
                pick_list(sources.clone(), Some(self.pair[side].clone()), move |s| cmd(
                    Command::Select(side, s.id)
                ))
                .width(Fill)
                .text_size(14)
                .padding(10)
            ]
            .spacing(7)
            .width(Fill)
        };
        let direction = row![
            source(0, if copy { "FROM" } else { "BASELINE" }),
            container(control(Icon::Swap, "Swap", Command::Swap).style(ui::quiet))
                .padding(Padding::default().top(20)),
            source(1, if copy { "TO" } else { "TARGET" })
        ]
        .spacing(12)
        .align_y(Center);
        let mut top = column![title, direction].spacing(18);
        if schemas && self.pair[0].kind != self.pair[1].kind {
            top = top.push(
                text("SQLite and DuckDB main, the MySQL database, SQL Server dbo and the Oracle schema are matched to PostgreSQL public. Types are compared as declared.")
                    .size(13)
                    .color(ui::ORANGE),
            );
        }
        let body = match &self.state {
            _ if copy => self.copy_view(),
            _ if !schemas => self.data_view(),
            State::Loading(_) => info("Reading both schemas…", ui::SOFT),
            State::Computing => info("Comparing tables and columns…", ui::SOFT),
            State::Failed(reason) => info(reason, ui::RED),
            State::Ready(report) if report.is_empty() => info(
                "No differences in the visible tables, columns or key references.",
                ui::ACCENT,
            ),
            State::Ready(report) => self.results(report),
        };
        let footer = self.notice.as_deref().unwrap_or(if copy {
            "Columns, rows, primary keys and foreign keys are copied. Defaults, automatic numbers, other indexes, checks and triggers are not, nor what a foreign key does on delete."
        } else if !schemas {
            "Rows pair up by the columns you choose. Numbers and dates that engines write in different ways count as equal."
        } else if self.is_filtered() {
            "Export filtered saves every match as Markdown. The other exports include all differences."
        } else {
            "Only visible schema metadata is compared. Export includes all differences."
        });
        column![
            container(top)
                .padding([18, 24])
                .width(Fill)
                .style(ui::surface(ui::PANEL)),
            divider(),
            body,
            divider(),
            container(text(footer).size(12).color(ui::SOFT))
                .padding([9, 24])
                .width(Fill)
                .style(ui::surface(ui::PANEL))
        ]
        .height(Fill)
        .into()
    }

    fn results<'a>(&'a self, report: &'a [Difference]) -> Element<'a, Action> {
        let mut filters = Row::new().spacing(6).align_y(Center);
        for kind in [None, Some(Kind::Added), Some(Kind::Removed), Some(Kind::Changed)] {
            let count = kind.map_or(report.len(), |k| report.iter().filter(|d| d.kind() == k).count());
            let title = format!("{}  {count}", kind.map(label).unwrap_or("All"));
            filters = filters.push(
                button(text(title).size(13).color(kind.map(color).unwrap_or(ui::TEXT)))
                    .style(if self.filter == kind {
                        ui::selected
                    } else {
                        ui::quiet
                    })
                    .padding([7, 10])
                    .on_press(cmd(Command::Filter(kind))),
            );
        }
        let search = text_input("Find a table or column", &self.search)
            .on_input(|s| cmd(Command::Search(s)))
            .style(ui::input)
            .size(13)
            .padding(9)
            .width(Fill);
        let mut toolbar = row![filters, search].spacing(18).align_y(Center);
        if self.is_filtered() && self.matches(report).next().is_some() {
            toolbar = toolbar.push(self.export("Export filtered", Export::Filtered));
        }
        let summary = summarize(report);
        let summary = row![
            counts("TABLES", summary.tables),
            counts("COLUMNS", summary.columns),
            space().width(Fill),
        ]
        .spacing(36)
        .align_y(Center);
        let mut problem = None;
        let summary = match &self.script {
            Script::Writing(read, _) => {
                let done = format!("Writing the script… {} tables read", read.load(Ordering::Relaxed));
                summary.push(text(done).size(13).color(ui::SOFT)).push(control(
                    Icon::Stop,
                    "Stop",
                    Command::StopScript,
                ))
            }
            script => {
                if let Script::Failed(error) = script {
                    problem = Some(text(error).size(13).color(ui::RED));
                }
                summary.push(
                    button(text("SQL to match baseline").size(13))
                        .style(ui::secondary)
                        .padding([7, 12])
                        .on_press(cmd(Command::Script)),
                )
            }
        };
        let headings = row![
            ui::heading("CHANGE").width(104),
            ui::heading("OBJECT").width(Length::FillPortion(3)),
            ui::heading("BASELINE").width(Length::FillPortion(4)),
            ui::heading("TARGET").width(Length::FillPortion(4)),
        ]
        .spacing(14);
        let mut rows = Column::new().width(Fill);
        let mut matches = self.matches(report).peekable();
        if matches.peek().is_none() {
            rows = rows.push(
                container(
                    text("No differences match these filters.")
                        .size(14)
                        .color(ui::MUTED),
                )
                .padding(24),
            );
        }
        for d in matches.by_ref().take(self.limit) {
            rows = rows.push(change(d)).push(divider());
        }
        if matches.next().is_some() {
            rows = rows.push(
                container(
                    button(text("Show more").size(13))
                        .style(ui::secondary)
                        .padding([7, 10])
                        .on_press(cmd(Command::More)),
                )
                .padding(12),
            );
        }
        column![
            container(column![summary].push(problem).push(toolbar).spacing(12))
                .padding([14, 24])
                .width(Fill),
            container(headings)
                .width(Fill)
                .padding([12, 24])
                .style(ui::surface(ui::RAISED)),
            scrollable(rows).height(Fill)
        ]
        .height(Fill)
        .into()
    }

    pub(super) fn matches<'a>(&self, report: &'a [Difference]) -> impl Iterator<Item = &'a Difference> {
        let query = self.search.trim().to_lowercase();
        let kind = self.filter;
        report.iter().filter(move |d| {
            kind.is_none_or(|k| d.kind() == k)
                && (query.is_empty()
                    || d.table.to_lowercase().contains(&query)
                    || d.column
                        .as_ref()
                        .is_some_and(|c| c.to_lowercase().contains(&query)))
        })
    }
}

fn counts(title: &'static str, counts: Counts) -> Element<'static, Action> {
    let count = |n: usize, kind: Kind| {
        text(format!("{n} {}", label(kind).to_lowercase()))
            .size(13)
            .color(if n == 0 { ui::MUTED } else { color(kind) })
    };
    row![
        ui::heading(title),
        count(counts.added, Kind::Added),
        count(counts.removed, Kind::Removed),
        count(counts.changed, Kind::Changed),
    ]
    .spacing(12)
    .align_y(Center)
    .into()
}

fn change(d: &Difference) -> Element<'_, Action> {
    let tint = color(d.kind());
    let tag = container(text(label(d.kind())).font(ui::BOLD).size(12).color(tint))
        .style(ui::frame(tint.scale_alpha(0.10), tint.scale_alpha(0.25)))
        .padding([4, 9]);
    let object = column![
        text(&d.table).font(ui::BOLD).size(14).color(ui::TEXT),
        text(d.column.as_deref().unwrap_or("Entire table"))
            .size(13)
            .color(ui::MUTED),
    ]
    .spacing(4)
    .width(Length::FillPortion(3));
    let line = row![
        container(tag).width(104),
        object,
        text(d.before.as_deref().unwrap_or("—"))
            .size(13)
            .color(if d.before.is_some() { ui::SOFT } else { ui::MUTED })
            .width(Length::FillPortion(4)),
        text(d.after.as_deref().unwrap_or("—"))
            .size(13)
            .color(if d.after.is_some() { ui::TEXT } else { ui::MUTED })
            .width(Length::FillPortion(4))
    ]
    .align_y(Center)
    .spacing(14);
    container(line).padding([6, 24]).width(Fill).into()
}
