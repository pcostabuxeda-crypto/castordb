//! Right-click menu of a table or view in the explorer, and the question asked
//! before it is emptied or dropped.
use castordb_core::design::{self, Removal};
use castordb_core::engine::Request;
use castordb_core::{DriverKind, TableInfo, TableKind};
use iced::advanced::widget::{Operation, Tree};
use iced::advanced::{layout, mouse, overlay, renderer, Clipboard, Layout, Shell, Widget};
use iced::keyboard::{self, key::Named, Key};
use iced::widget::{
    button, column, container, mouse_area, opaque, responsive, row, scrollable, space, text, Column,
};
use iced::{
    event, window, Center, Element, Event, Fill, Font, Length, Point, Rectangle, Renderer, Size, Task, Theme,
    Vector,
};

use super::{formatting, App, ConnectionState, Message};
use crate::design::{self as ui, Icon};
use crate::structure;

#[cfg(test)]
mod tests;

const WIDTH: f32 = 210.0;
const ITEM_HEIGHT: f32 = 28.0;
const RULE_HEIGHT: f32 = 9.0;
const PADDING: f32 = 6.0;

#[derive(Clone, Debug)]
pub enum Action {
    /// A right click on this table; [`Action::At`] says where.
    Target(TableInfo),
    At(Point),
    Choose(Choice),
    /// Close the menu or the question. Stops a statement that is running.
    Close,
    Run,
    Done(Result<(), String>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Choice {
    Open,
    Structure,
    CopyName,
    Modify,
    Remove(Removal),
}

fn msg(action: Action) -> Message {
    Message::TableMenu(action)
}

// Listen even when the filter of the explorer captures Escape to release focus.
pub(super) fn navigation(event: Event, _: event::Status, _: window::Id) -> Option<Message> {
    match event {
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Named(Named::Escape),
            ..
        }) => Some(Message::Cancel),
        _ => None,
    }
}

pub(super) enum Popup {
    /// Drawn once it has a place.
    Menu(TableInfo, Option<Point>),
    Ask(Question),
}

pub(super) struct Question {
    target: TableInfo,
    removal: Removal,
    sql: String,
    kind: DriverKind,
    error: Option<String>,
    /// Dropping it cancels the statement.
    running: Option<iced::task::Handle>,
}

fn choices(view: bool, can_write: bool) -> Vec<Choice> {
    let mut choices = vec![Choice::Open, Choice::Structure, Choice::CopyName];
    if can_write {
        if !view {
            choices.extend([Choice::Modify, Choice::Remove(Removal::Empty)]);
        }
        choices.push(Choice::Remove(Removal::Drop));
    }
    choices
}

impl App {
    /// While the menu or the question is open, nothing else may run underneath.
    /// Returns true if `message` stops here.
    pub(super) fn table_menu_holds(&mut self, message: &Message) -> bool {
        let running = match &self.table_menu {
            None => return false,
            Some(Popup::Menu(..)) => false,
            Some(Popup::Ask(question)) => question.running.is_some(),
        };
        match message {
            Message::TableMenu(_)
            | Message::Engine(_)
            | Message::ChartSaved(_)
            | Message::FileSaved { .. }
            | Message::HistoryLoaded(_)
            | Message::HistorySaved(_)
            | Message::ProfilesSaved(_)
            | Message::ProfilesLoaded(_)
            | Message::RendererSaved(_)
            | Message::Format(formatting::Action::Loaded(_) | formatting::Action::Saved(_)) => false,
            Message::CloseWindow(_) if !running => {
                self.table_menu = None;
                false
            }
            // Stopping takes its button, not a stray key.
            Message::Cancel if !running => {
                self.table_menu = None;
                true
            }
            _ => true,
        }
    }

    pub(super) fn table_menu_action(&mut self, action: Action) -> Task<Message> {
        match action {
            Action::Target(target) if self.import.is_none() => {
                self.table_menu = Some(Popup::Menu(target, None));
            }
            Action::Target(_) => {}
            Action::At(point) => {
                if let Some(Popup::Menu(_, at @ None)) = &mut self.table_menu {
                    *at = Some(point);
                }
            }
            Action::Choose(choice) => {
                if let Some(Popup::Menu(target, _)) = self.table_menu.take() {
                    return self.choose(target, choice);
                }
            }
            Action::Close => {
                if let Some(Popup::Ask(question)) = &mut self.table_menu {
                    if question.running.take().is_some() {
                        question.error = Some("Stopped.".into());
                        // It can have finished just before.
                        self.send(Request::RefreshTables);
                        return Task::none();
                    }
                }
                self.table_menu = None;
            }
            Action::Run => return self.remove(),
            Action::Done(result) => {
                let Some(Popup::Ask(question)) = &mut self.table_menu else {
                    return Task::none();
                };
                if question.running.take().is_none() {
                    return Task::none();
                }
                if let Err(error) = result {
                    question.error = Some(error);
                    return Task::none();
                }
                let (target, removal) = (question.target.clone(), question.removal);
                self.table_menu = None;
                let done = match removal {
                    Removal::Empty => "Emptied",
                    Removal::Drop => "Dropped",
                };
                let done = format!("{done} {}", target.table.display_name());
                let shown = !self.home && self.tab().preview_of.as_ref() == Some(&target.table);
                let task = if removal == Removal::Empty && shown {
                    self.refresh_preview()
                } else {
                    Task::none()
                };
                self.changed_table = Some(done);
                self.send(Request::RefreshTables);
                return task;
            }
        }
        Task::none()
    }

    fn choose(&mut self, target: TableInfo, choice: Choice) -> Task<Message> {
        let ConnectionState::Connected { kind, .. } = self.connection else {
            return Task::none();
        };
        if !choices(target.kind == TableKind::View, !self.safety.read_only).contains(&choice) {
            return Task::none();
        }
        match choice {
            Choice::Open => {
                let same = |node: &crate::sidebar::TableNode| node.info.table == target.table;
                let index = self.tables.iter().position(same);
                index.map_or_else(Task::none, |index| self.update(Message::OpenTable(index)))
            }
            Choice::Structure => self.update(Message::Structure(structure::Action::Open(target.table))),
            Choice::CopyName => {
                self.notice = Some("Name copied".into());
                iced::clipboard::write(target.table.display_name())
            }
            Choice::Modify if !self.blocked_by_transaction() => {
                let task = self.update(Message::Structure(structure::Action::Open(target.table)));
                if let Some(view) = &mut self.structure {
                    view.modify = true;
                }
                task
            }
            // On another connection it would wait for the transaction forever,
            // and in the same one MySQL and Oracle would commit it.
            Choice::Remove(removal) if !self.blocked_by_transaction() => {
                self.table_menu = Some(Popup::Ask(Question {
                    sql: removal.sql(kind, &target),
                    target,
                    removal,
                    kind,
                    error: None,
                    running: None,
                }));
                Task::none()
            }
            Choice::Modify | Choice::Remove(_) => Task::none(),
        }
    }

    fn remove(&mut self) -> Task<Message> {
        let Some((engine, _)) = self.engine_and_kind() else {
            return Task::none();
        };
        if self.safety.read_only || self.blocked_by_transaction() {
            return Task::none();
        }
        let Some(Popup::Ask(question)) = &mut self.table_menu else {
            return Task::none();
        };
        if question.running.is_some() {
            return Task::none();
        }
        let script = question.sql.clone();
        let run = async move {
            let result = design::run(engine, script).await;
            result.map_err(|error| error.to_string())
        };
        let (task, handle) = Task::perform(run, |result| msg(Action::Done(result))).abortable();
        question.running = Some(handle.abort_on_drop());
        question.error = None;
        // A preview that has more rows to read keeps the table locked.
        let table = question.target.table.clone();
        let previews = self
            .tabs
            .iter()
            .filter(|tab| tab.preview_of.as_ref() == Some(&table));
        for id in previews.filter_map(|tab| tab.query).collect::<Vec<_>>() {
            self.send(Request::Cancel { id });
        }
        task
    }

    /// The layer over the whole window, if the menu or its question is open.
    pub(super) fn table_menu_view(&self) -> Option<Element<'_, Message>> {
        match self.table_menu.as_ref()? {
            Popup::Menu(target, at) => {
                let at = (*at)?;
                let can_write = !self.safety.read_only;
                Some(opaque(responsive(move |window| {
                    menu(target, can_write, at, window)
                })))
            }
            Popup::Ask(question) => Some(opaque(
                container(self.question(question))
                    .center(Fill)
                    .style(ui::surface(ui::BASE.scale_alpha(0.78))),
            )),
        }
    }

    fn question<'a>(&'a self, question: &'a Question) -> Element<'a, Message> {
        let label = match &self.connection {
            ConnectionState::Connected { label, .. } => label.as_str(),
            _ => "",
        };
        let view = question.target.kind == TableKind::View;
        let name = question.target.table.display_name();
        let (title, effect, run) = match question.removal {
            Removal::Empty => (
                format!("Empty {name}?"),
                "This deletes every row of the table. It cannot be undone.",
                "Empty table",
            ),
            Removal::Drop if view => (
                format!("Drop the view {name}?"),
                "This deletes the view. The rows of its tables stay.",
                "Drop view",
            ),
            Removal::Drop => (
                format!("Drop the table {name}?"),
                "This deletes the table with all its rows. It cannot be undone.",
                "Drop table",
            ),
        };
        let running = question.running.is_some();
        // Both statements delete rows there, so the keys of other tables act.
        let cascades = !view && question.kind.is_sqlite();
        let buttons = row![
            running.then(|| text("Working… Another query may be using it.")
                .size(13)
                .color(ui::SOFT)),
            space().width(Fill),
            button(if running { "Stop" } else { "Cancel" })
                .style(ui::secondary)
                .padding([8, 14])
                .on_press(msg(Action::Close)),
            button(run)
                .style(ui::danger)
                .padding([8, 14])
                .on_press_maybe((!running).then_some(msg(Action::Run))),
        ]
        .align_y(Center)
        .spacing(10);
        let sql = text(&question.sql)
            .size(13)
            .font(Font::MONOSPACE)
            .wrapping(text::Wrapping::WordOrGlyph);
        let prompt = column![
            text(format!("{}  ·  {label}", self.safety.environment))
                .size(14)
                .font(ui::BOLD)
                .color(self.safety.tint()),
            text(title)
                .size(20)
                .font(ui::BOLD)
                .wrapping(text::Wrapping::WordOrGlyph),
            text(effect).size(14).color(ui::SOFT),
            cascades.then(|| {
                text("Rows of other tables that point here with ON DELETE CASCADE are deleted too.")
                    .size(14)
                    .color(ui::ORANGE)
            }),
            container(sql)
                .padding(12)
                .width(Fill)
                .style(ui::frame(ui::BASE, ui::LINE)),
            question.error.as_ref().map(|error| {
                let error = text(error)
                    .size(13)
                    .color(ui::RED)
                    .wrapping(text::Wrapping::WordOrGlyph);
                container(scrollable(container(error).width(Fill))).max_height(160)
            }),
            buttons,
        ]
        .spacing(16);
        container(prompt)
            .padding(24)
            .max_width(540)
            .style(ui::surface(ui::RAISED))
            .into()
    }
}

fn menu<'a>(target: &TableInfo, can_write: bool, at: Point, window: Size) -> Element<'a, Message> {
    let view = target.kind == TableKind::View;
    let mut list = Column::new();
    let mut height = PADDING * 2.0;
    for choice in choices(view, can_write) {
        let (icon, label) = match choice {
            Choice::Open => (Icon::Table, "Open"),
            Choice::Structure => (Icon::Columns, "Structure"),
            Choice::CopyName => (Icon::Copy, "Copy name"),
            Choice::Modify => (Icon::Edit, "Rename or modify…"),
            Choice::Remove(Removal::Empty) => (Icon::Close, "Empty table…"),
            Choice::Remove(Removal::Drop) if view => (Icon::Trash, "Drop view…"),
            Choice::Remove(Removal::Drop) => (Icon::Trash, "Drop table…"),
        };
        let starts_changes = choice == Choice::Modify || (view && matches!(choice, Choice::Remove(_)));
        if starts_changes {
            list = list.push(container(ui::divider()).padding(4));
            height += RULE_HEIGHT;
        }
        let entry = row![icon.draw(14.0, ui::MUTED), text(label).size(13)]
            .spacing(9)
            .align_y(Center);
        list = list.push(
            button(entry)
                .width(Fill)
                .height(ITEM_HEIGHT)
                .padding([0, 10])
                .style(ui::quiet)
                .on_press(msg(Action::Choose(choice))),
        );
        height += ITEM_HEIGHT;
    }
    let menu = container(list)
        .width(WIDTH)
        .padding(PADDING)
        // No shadow: tiny-skia redraws all of it on every hover, so it turns black.
        .style(ui::frame(ui::RAISED, ui::LINE));
    let at = inside(at, Size::new(WIDTH, height), window);
    let close = || msg(Action::Close);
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

/// Moves a menu of `size` that opens at `at` so that the window shows all of it.
fn inside(at: Point, size: Size, window: Size) -> Point {
    Point::new(
        at.x.min(window.width - size.width).max(0.0),
        at.y.min(window.height - size.height).max(0.0),
    )
}

/// Says where a right click happened, which a mouse area does not. The point is
/// from the corner of `content`, which must be that of the menu's layer too: the
/// bar of the workspaces moves both. Inside a scrollable it would be wrong.
pub(crate) fn pointer<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    Element::new(Pointer(content.into()))
}

struct Pointer<'a>(Element<'a, Message>);

impl Widget<Message, Theme, Renderer> for Pointer<'_> {
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.0)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.0));
    }

    fn size(&self) -> Size<Length> {
        self.0.as_widget().size()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        let content = self.0.as_widget_mut();
        content.layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer, op: &mut dyn Operation) {
        let content = self.0.as_widget_mut();
        content.operate(&mut tree.children[0], layout, renderer, op);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.0.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        // After the table has named itself.
        if let (Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)), Some(point)) =
            (event, cursor.position_in(layout.bounds()))
        {
            shell.publish(msg(Action::At(point)));
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        let content = self.0.as_widget();
        content.mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let content = self.0.as_widget();
        content.draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        let content = self.0.as_widget_mut();
        content.overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}
