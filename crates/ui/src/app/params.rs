//! Asks for the values of `:name` parameters before a query runs.
#[cfg(test)]
mod tests;

use super::{App, ConnectionState, Message};
use crate::design as ui;
use crate::editor::RunScope;
use castordb_core::params::{self, Param};
use iced::advanced::widget::{self, operation::focusable};
use iced::keyboard::{self, key::Named, Key};
use iced::widget::{button, column, container, opaque, operation, row, scrollable, space, text, text_input};
use iced::{event, window, Center, Element, Fill, Task};
use std::collections::BTreeMap;

const FIELDS: &str = "query-parameters";

fn input_id(index: usize) -> widget::Id {
    format!("query-parameter-{index}").into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Number,
    Null,
}

#[derive(Clone, Debug)]
pub enum Action {
    Value(usize, String),
    Kind(usize, Kind),
    Tab { backwards: bool },
    Submit,
}

fn msg(action: Action) -> Message {
    Message::Params(action)
}

/// One value, kept in memory until the workspace closes. Never saved.
#[derive(Default)]
pub(super) struct Field {
    text: String,
    /// Follows the text until the user picks a type.
    kind: Option<Kind>,
}

impl Field {
    fn kind(&self) -> Kind {
        self.kind.unwrap_or_else(|| {
            let digits = self.text.trim().trim_start_matches(['-', '+']);
            // Leading zeros matter in codes such as 08001.
            let code = digits.starts_with('0') && digits[1..].starts_with(|c: char| c.is_ascii_digit());
            if params::is_number(&self.text) && !code {
                Kind::Number
            } else {
                Kind::Text
            }
        })
    }

    fn param(&self) -> Param {
        match self.kind() {
            Kind::Text => Param::Text(self.text.clone()),
            Kind::Number => Param::Number(self.text.clone()),
            Kind::Null => Param::Null,
        }
    }
}

/// The question on screen. `scope` is `None` for Explain.
pub(super) struct Prompt {
    sql: String,
    scope: Option<RunScope>,
    names: Vec<String>,
    error: Option<String>,
}

// Listen even when an input captures Escape to release focus.
pub(super) fn navigation(event: iced::Event, _: event::Status, _: window::Id) -> Option<Message> {
    let iced::Event::Keyboard(keyboard::Event::KeyPressed {
        key,
        modifiers,
        repeat: false, // Holding Ctrl+Enter must not accept the old values.
        ..
    }) = event
    else {
        return None;
    };
    match key.as_ref() {
        Key::Named(Named::Escape) => Some(Message::Cancel),
        Key::Named(Named::Enter) => Some(msg(Action::Submit)),
        Key::Named(Named::Tab) if !modifiers.command() && !modifiers.alt() => Some(msg(Action::Tab {
            backwards: modifiers.shift(),
        })),
        _ => None,
    }
}

/// Moves only between these fields: the editor behind them takes focus too.
pub(super) fn tab<T: Send + 'static>(backwards: bool) -> Box<dyn widget::Operation<T>> {
    if backwards {
        Box::new(widget::operation::scope(
            FIELDS.into(),
            focusable::focus_previous(),
        ))
    } else {
        Box::new(widget::operation::scope(FIELDS.into(), focusable::focus_next()))
    }
}

impl App {
    /// Runs or explains `sql`, first asking for its parameters if it has any.
    pub(super) fn with_params(&mut self, sql: String, scope: Option<RunScope>) -> Task<Message> {
        let ConnectionState::Connected { kind, .. } = self.connection else {
            return Task::none();
        };
        let names = params::names(kind, &sql);
        if names.is_empty() {
            let bound = sql.clone();
            return self.run_bound(sql, bound, scope);
        }
        for name in &names {
            self.params.entry(name.clone()).or_default();
        }
        let first = input_id(self.first_input(&names));
        self.notice = None;
        self.prompt = Some(Prompt {
            sql,
            scope,
            names,
            error: None,
        });
        operation::focus(first.clone()).chain(operation::select_all(first))
    }

    /// A NULL field takes focus too, but shows no cursor and ignores typing.
    fn first_input(&self, names: &[String]) -> usize {
        names
            .iter()
            .position(|name| {
                self.params
                    .get(name)
                    .is_some_and(|field| field.kind() != Kind::Null)
            })
            .unwrap_or(0)
    }

    fn run_bound(&mut self, sql: String, bound: String, scope: Option<RunScope>) -> Task<Message> {
        match scope {
            Some(scope) => self.confirm(sql, bound, scope),
            None => self.request_plan(bound),
        }
    }

    pub(super) fn param_action(&mut self, action: Action) -> Task<Message> {
        let Some(prompt) = &mut self.prompt else {
            return Task::none();
        };
        prompt.error = None;
        match action {
            Action::Value(index, value) => {
                if let Some(field) = prompt.names.get(index).and_then(|name| self.params.get_mut(name)) {
                    field.text = value;
                }
            }
            Action::Kind(index, kind) => {
                if let Some(field) = prompt.names.get(index).and_then(|name| self.params.get_mut(name)) {
                    field.kind = Some(kind);
                }
                return operation::focus(input_id(index));
            }
            Action::Tab { backwards } => return widget::operate(tab(backwards)),
            Action::Submit => {
                let ConnectionState::Connected { kind, .. } = self.connection else {
                    self.prompt = None;
                    return Task::none();
                };
                let values: BTreeMap<_, _> = prompt
                    .names
                    .iter()
                    .filter_map(|name| Some((name.clone(), self.params.get(name)?.param())))
                    .collect();
                match params::bind(kind, &prompt.sql, &values) {
                    Err(error) => prompt.error = Some(error),
                    Ok(bound) => {
                        if let Some(prompt) = self.prompt.take() {
                            return self.run_bound(prompt.sql, bound, prompt.scope);
                        }
                    }
                }
            }
        }
        Task::none()
    }

    pub(super) fn prompt_view<'a>(&'a self, prompt: &'a Prompt) -> Element<'a, Message> {
        let mut fields = column![].spacing(14);
        for (index, name) in prompt.names.iter().enumerate() {
            let Some(field) = self.params.get(name) else {
                continue;
            };
            let current = field.kind();
            let mut kinds = row![].spacing(4);
            for (kind, label) in [
                (Kind::Text, "Text"),
                (Kind::Number, "Number"),
                (Kind::Null, "NULL"),
            ] {
                kinds = kinds.push(
                    button(text(label).size(12))
                        .padding([4, 9])
                        .style(if kind == current { ui::selected } else { ui::quiet })
                        .on_press(msg(Action::Kind(index, kind))),
                );
            }
            let null = current == Kind::Null;
            let hint = match current {
                Kind::Text => "Empty text",
                Kind::Number => "Number",
                Kind::Null => "NULL",
            };
            let input = text_input(hint, if null { "" } else { &field.text })
                .id(input_id(index))
                .style(ui::input)
                .size(14)
                .padding(9)
                .on_input_maybe((!null).then_some(move |value| msg(Action::Value(index, value))));
            fields = fields.push(
                column![
                    row![
                        text(format!(":{name}"))
                            .size(13)
                            .font(iced::Font::MONOSPACE)
                            .color(ui::ACCENT)
                            .width(Fill),
                        kinds
                    ]
                    .spacing(8)
                    .align_y(Center),
                    input
                ]
                .spacing(5),
            );
        }
        let run = if prompt.scope.is_some() { "Run" } else { "Explain" };
        let panel = column![
            text("Query parameters").size(20).font(ui::BOLD),
            text("CastorDB quotes each value for this database. History keeps the query without them.")
                .size(13)
                .color(ui::SOFT),
            container(scrollable(
                container(fields)
                    .id(FIELDS)
                    .padding(iced::Padding::ZERO.right(12))
            ))
            .max_height(420),
            prompt
                .error
                .as_deref()
                .map(|error| text(error).size(13).color(ui::RED)),
            row![
                text(format!("Tab  Next      Enter  {run}      Esc  Cancel"))
                    .size(12)
                    .color(ui::MUTED),
                space().width(Fill),
                button("Cancel")
                    .style(ui::secondary)
                    .padding([8, 14])
                    .on_press(Message::Cancel),
                button(run)
                    .style(ui::primary)
                    .padding([8, 14])
                    .on_press(msg(Action::Submit)),
            ]
            .spacing(10)
            .align_y(Center),
        ]
        .spacing(16);
        let panel = container(panel)
            .padding(24)
            .max_width(560)
            .style(ui::surface(ui::RAISED));
        opaque(
            container(panel)
                .center(Fill)
                .style(ui::surface(ui::BASE.scale_alpha(0.78))),
        )
    }
}
