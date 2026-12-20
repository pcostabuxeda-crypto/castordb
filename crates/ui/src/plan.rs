//! The plan belongs to a tab, independently of its result cursor and grid.
use crate::app::Message;
use crate::design::{self as ui, Icon};
use castordb_core::engine::QueryId;
use castordb_core::plan::{Access, Step};
use iced::widget::{button, column, container, row, scrollable, space, text, Column};
use iced::{Center, Element, Fill, Padding};
use std::collections::HashSet;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum Action {
    Open,
    Close,
    Toggle(usize),
}

pub struct Plan {
    pub id: QueryId,
    pub result: Option<Result<Arc<[Step]>, String>>,
    collapsed: HashSet<usize>,
}

impl Plan {
    pub fn loading(id: QueryId) -> Self {
        Self {
            id,
            result: None,
            collapsed: HashSet::new(),
        }
    }

    pub fn toggle(&mut self, index: usize) {
        if !self.collapsed.remove(&index) {
            self.collapsed.insert(index);
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let mut header = row![Icon::Diagram.draw(17.0, ui::ACCENT), ui::heading("QUERY PLAN")]
            .align_y(Center)
            .spacing(10);
        let body = match &self.result {
            None => message("Requesting estimates…", ui::SOFT),
            Some(Err(error)) => message(error, ui::RED),
            Some(Ok(steps)) if steps.is_empty() => message("The database returned no plan steps.", ui::MUTED),
            Some(Ok(steps)) => {
                let indexes = steps.iter().filter(|s| s.access == Access::Index).count();
                let scans = steps.iter().filter(|s| s.access == Access::Scan).count();
                header = header
                    .push(
                        text(if steps.len() == 1 {
                            String::from("1 step")
                        } else {
                            format!("{} steps", steps.len())
                        })
                        .size(12)
                        .color(ui::MUTED),
                    )
                    .push(badge(format!("Index  {indexes}"), ui::ACCENT))
                    .push(badge(format!("Scan  {scans}"), ui::ORANGE));
                let mut tree = Column::new().spacing(5).padding([12, 14]).width(Fill);
                for (i, step) in visible(steps, &self.collapsed) {
                    let parent = steps.get(i + 1).is_some_and(|next| next.depth > step.depth);
                    let (icon, color) = match step.access {
                        Access::Index => (Icon::Key, ui::ACCENT),
                        Access::Scan => (Icon::Table, ui::ORANGE),
                        Access::Other => (Icon::Diagram, ui::BLUE),
                    };
                    let mut line = row![].align_y(Center).spacing(9);
                    if parent {
                        let arrow = if self.collapsed.contains(&i) {
                            Icon::Right
                        } else {
                            Icon::Down
                        };
                        line = line.push(
                            button(arrow.draw(15.0, ui::SOFT))
                                .style(ui::quiet)
                                .padding(3)
                                .on_press(Message::Plan(Action::Toggle(i))),
                        );
                    } else {
                        line = line.push(space().width(21));
                    }
                    line = line
                        .push(icon.draw(16.0, color))
                        .push(text(step.operation.clone()).color(color).size(13).font(ui::BOLD))
                        .push(text(step.detail.clone()).color(ui::TEXT).size(13).width(Fill));
                    if let Some(rows) = step.rows {
                        line = line.push(text(format!("Est. rows  {rows}")).size(12).color(ui::SOFT));
                    }
                    if let Some(cost) = step.cost {
                        line = line.push(text(format!("Cost  {cost:.2}")).size(12).color(ui::BLUE));
                    }
                    let node = container(line)
                        .width(Fill)
                        .padding([9, 10])
                        .style(ui::frame(ui::PANEL, ui::LINE));
                    let indent = (step.depth.min(10) * 22) as f32;
                    let branch = row![
                        container(space()).width(2).height(22).style(ui::surface(color)),
                        node,
                    ]
                    .spacing(6)
                    .align_y(Center);
                    tree = tree.push(container(branch).padding(Padding::default().left(indent)));
                }
                scrollable(tree).height(Fill).into()
            }
        };
        let header = header.push(space().width(Fill)).push(ui::action(
            Icon::Close,
            "Close plan",
            Message::Plan(Action::Close),
        ));
        column![
            ui::divider(),
            container(header)
                .padding([0, 14])
                .height(44)
                .align_y(Center)
                .width(Fill)
                .style(ui::surface(ui::PANEL)),
            ui::divider(),
            body
        ]
        .into()
    }
}

fn visible<'a>(steps: &'a [Step], collapsed: &'a HashSet<usize>) -> impl Iterator<Item = (usize, &'a Step)> {
    let mut hidden_below = None;
    steps.iter().enumerate().filter(move |(i, step)| {
        if hidden_below.is_some_and(|depth| step.depth > depth) {
            return false;
        }
        hidden_below = collapsed.contains(i).then_some(step.depth);
        true
    })
}

fn badge(label: String, color: iced::Color) -> Element<'static, Message> {
    container(text(label).size(12).color(color))
        .padding([3, 8])
        .style(ui::frame(color.scale_alpha(0.09), color.scale_alpha(0.2)))
        .into()
}

fn message(label: &str, color: iced::Color) -> Element<'_, Message> {
    scrollable(
        container(text(label).size(14).color(color))
            .padding(18)
            .width(Fill),
    )
    .height(Fill)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding_hides_only_descendants_and_remembers_nested_folds() {
        let steps = [0, 1, 2, 1, 0].map(|depth| Step {
            depth,
            operation: "Join".into(),
            detail: String::new(),
            access: Access::Other,
            rows: None,
            cost: None,
        });
        let mut plan = Plan::loading(1);
        let indexes = |plan: &Plan| {
            visible(&steps, &plan.collapsed)
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        };
        plan.toggle(1);
        assert_eq!(indexes(&plan), [0, 1, 3, 4]);
        plan.toggle(0);
        assert_eq!(indexes(&plan), [0, 4]);
        plan.toggle(0);
        assert_eq!(indexes(&plan), [0, 1, 3, 4]);
    }
}
