//! Shared colour, typography and controls for the desktop workspace.

use std::borrow::Borrow;
use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};

use iced::widget::{
    button, container, pick_list as list, responsive, row, svg, text, text_input, tooltip, Button,
    Responsive, Svg,
};
use iced::{color, font, Border, Color, Element, Font, Padding, Theme};

use crate::app::Message;

/// A colour of the interface in the dark and the light theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    dark: Color,
    light: Color,
}

pub const fn tone(dark: Color, light: Color) -> Tone {
    Tone { dark, light }
}

impl Tone {
    pub fn get(self) -> Color {
        if is_light() {
            self.light
        } else {
            self.dark
        }
    }

    pub fn scale_alpha(self, factor: f32) -> Color {
        self.get().scale_alpha(factor)
    }
}

impl From<Tone> for Color {
    fn from(tone: Tone) -> Self {
        tone.get()
    }
}

impl From<Tone> for iced::Background {
    fn from(tone: Tone) -> Self {
        tone.get().into()
    }
}

/// `#rrggbb`, for the SVG drawings.
impl std::fmt::Display for Tone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [r, g, b, _] = self.get().into_rgba8();
        write!(f, "#{r:02x}{g:02x}{b:02x}")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Appearance {
    #[default]
    Dark,
    Light,
    System,
}

thread_local! {
    // Iced updates and draws on one thread, and each test gets its own.
    static CHOICE: Cell<Appearance> = const { Cell::new(Appearance::Dark) };
    static SYSTEM_IS_LIGHT: Cell<bool> = const { Cell::new(false) };
    static ZOOM: Cell<u16> = const { Cell::new(100) };
}

const ZOOMS: [u16; 8] = [80, 90, 100, 110, 125, 150, 175, 200];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zoom {
    In,
    Out,
    Reset,
}

/// Size of the whole window's contents, in percent.
pub fn zoom() -> u16 {
    ZOOM.get()
}

/// Any other value comes from an edited file and means 100%.
pub fn set_zoom(percent: u16) {
    ZOOM.set(if ZOOMS.contains(&percent) { percent } else { 100 });
}

pub fn change_zoom(change: Zoom) {
    let now = zoom();
    let next = match change {
        Zoom::In => ZOOMS.into_iter().find(|&percent| percent > now),
        Zoom::Out => ZOOMS.into_iter().rev().find(|&percent| percent < now),
        Zoom::Reset => Some(100),
    };
    ZOOM.set(next.unwrap_or(now));
}

pub fn appearance() -> Appearance {
    CHOICE.get()
}

pub fn set_appearance(choice: Appearance) {
    CHOICE.set(choice);
}

pub fn set_system(mode: iced::theme::Mode) {
    SYSTEM_IS_LIGHT.set(mode == iced::theme::Mode::Light);
}

pub fn is_light() -> bool {
    match CHOICE.get() {
        Appearance::Dark => false,
        Appearance::Light => true,
        Appearance::System => SYSTEM_IS_LIGHT.get(),
    }
}

pub const BASE: Tone = tone(color!(0x13161d), color!(0xffffff));
pub const PANEL: Tone = tone(color!(0x191d26), color!(0xf5f7fa));
pub const RAISED: Tone = tone(color!(0x222834), color!(0xe8ecf2));
pub const LINE: Tone = tone(color!(0x303744), color!(0xd3dae4));
pub const TEXT: Tone = tone(color!(0xe9edf5), color!(0x1a2230));
pub const SOFT: Tone = tone(color!(0xbac4d3), color!(0x3d4a5e));
pub const MUTED: Tone = tone(color!(0x95a3b9), color!(0x566378));
pub const ACCENT: Tone = tone(color!(0x5de0bf), color!(0x0b6b58));
pub const TINT: Tone = tone(color!(0x193934), color!(0xd3f0e8));
pub const ORANGE: Tone = tone(color!(0xffb378), color!(0x9a4a06));
pub const RED: Tone = tone(color!(0xff8995), color!(0xb42338));
pub const BLUE: Tone = tone(color!(0x87bbff), color!(0x1c5cb0));
/// NULL values, booleans and SQL keywords.
pub const PURPLE: Tone = tone(color!(0xc9aedc), color!(0x7a3f9d));
pub const SELECTION: Tone = tone(color!(0x295970), color!(0xb5d9ee));
pub const BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..Font::DEFAULT
};

pub fn theme() -> Theme {
    // The editor highlights its text again only when the theme's name changes.
    Theme::custom_with_fn(
        if is_light() { "Castor Light" } else { "Castor" },
        iced::theme::Palette {
            background: BASE.get(),
            text: TEXT.get(),
            primary: ACCENT.get(),
            success: ACCENT.get(),
            warning: ORANGE.get(),
            danger: RED.get(),
        },
        |palette| {
            let mut extended = iced::theme::palette::Extended::generate(palette);
            if is_light() {
                // Dropdowns: the generated gray does not match the other surfaces.
                extended.background.weak.color = RAISED.get();
            }
            extended
        },
    )
}

pub fn surface(color: impl Into<Color>) -> impl Fn(&Theme) -> container::Style {
    let color = color.into();
    move |_| container::Style::default().background(color)
}

pub fn frame(color: impl Into<Color>, edge: impl Into<Color>) -> impl Fn(&Theme) -> container::Style {
    let (color, edge) = (color.into(), edge.into());
    move |_| {
        container::Style::default().background(color).border(Border {
            color: edge,
            width: 1.0,
            radius: 6.0.into(),
        })
    }
}

pub fn input(_: &Theme, status: text_input::Status) -> text_input::Style {
    let edge = match status {
        text_input::Status::Focused { .. } => ACCENT,
        text_input::Status::Hovered => MUTED,
        _ => LINE,
    };
    text_input::Style {
        background: BASE.get().into(),
        border: Border {
            color: edge.get(),
            width: 1.0,
            radius: 5.0.into(),
        },
        value: TEXT.get(),
        icon: MUTED.get(),
        placeholder: MUTED.get(),
        selection: SELECTION.get(),
    }
}

/// Holds an editor with rows `row` high and gives it the padding to show only
/// whole ones. Iced's software renderer (0.14) draws a cut row over the padding
/// and never cleans it.
pub fn whole_rows<'a, M: 'a>(
    padding: impl Into<Padding>,
    row: f32,
    editor: impl Fn(Padding) -> Element<'a, M> + 'a,
) -> Responsive<'a, M> {
    let padding = padding.into();
    responsive(move |size| editor(fit_rows(padding, row, size.height)))
}

fn fit_rows(padding: Padding, row: f32, height: f32) -> Padding {
    let spare = (height - padding.top - padding.bottom).max(0.0) % row;
    padding.bottom(padding.bottom + spare)
}

/// Iced's list. Its software renderer (0.14) repaints only the lower half of the
/// value when nothing else changes, so the border changes with it.
pub fn pick_list<'a, T, L, V, M: Clone>(
    options: L,
    selected: Option<V>,
    on_selected: impl Fn(T) -> M + 'a,
) -> list::PickList<'a, T, L, V, M>
where
    T: ToString + PartialEq + Clone + 'a,
    L: Borrow<[T]> + 'a,
    V: Borrow<T> + 'a,
{
    let value = selected.as_ref().map(|value| value.borrow().to_string());
    list(options, selected, on_selected).style(move |theme, status| picker(theme, status, value.as_deref()))
}

fn picker(theme: &Theme, status: list::Status, value: Option<&str>) -> list::Style {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    let mut style = list::default(theme, status);
    // Up to a hundredth of a pixel: a repaint, but nothing to see.
    style.border.radius.top_left += (hasher.finish() % 10_000) as f32 * 1e-6;
    style
}

fn control(
    bg: impl Into<Color>,
    fg: impl Into<Color>,
    hover: impl Into<Color>,
    status: button::Status,
) -> button::Style {
    let (bg, fg, hover) = (bg.into(), fg.into(), hover.into());
    let (bg, fg) = match status {
        button::Status::Active => (bg, fg),
        button::Status::Disabled => (bg.scale_alpha(0.35), fg.scale_alpha(0.5)),
        button::Status::Hovered => (hover, fg),
        button::Status::Pressed => (hover.scale_alpha(0.72), fg),
    };
    button::Style {
        background: Some(bg.into()),
        text_color: fg,
        border: Border::default().rounded(5),
        ..Default::default()
    }
}

pub fn primary(_: &Theme, status: button::Status) -> button::Style {
    control(
        ACCENT,
        tone(color!(0x08251f), color!(0xffffff)),
        tone(color!(0x8febd2), color!(0x095546)),
        status,
    )
}

pub fn secondary(_: &Theme, status: button::Status) -> button::Style {
    control(RAISED, TEXT, LINE, status)
}

pub fn quiet(_: &Theme, status: button::Status) -> button::Style {
    control(Color::TRANSPARENT, SOFT, LINE, status)
}

pub fn selected(_: &Theme, status: button::Status) -> button::Style {
    control(TINT, ACCENT, tone(color!(0x234943), color!(0xbfe7dc)), status)
}

pub fn danger(_: &Theme, status: button::Status) -> button::Style {
    control(
        Color::TRANSPARENT,
        RED,
        tone(color!(0x462833), color!(0xfbdfe3)),
        status,
    )
}

pub fn heading(label: &str) -> iced::widget::Text<'_> {
    text(label).size(11).font(BOLD).color(MUTED)
}

pub fn divider() -> Element<'static, Message> {
    container(iced::widget::space())
        .width(iced::Fill)
        .height(1)
        .style(surface(LINE))
        .into()
}

pub fn logo(size: f32) -> Svg<'static> {
    svg(svg::Handle::from_memory(
        include_bytes!("../assets/castor.svg").as_slice(),
    ))
    .width(size)
    .height(size)
}

#[derive(Clone, Copy)]
pub enum Icon {
    Diagram,
    Columns,
    Function,
    Search,
    Filter,
    Database,
    Table,
    View,
    Code,
    Folder,
    Panel,
    Inspect,
    Plus,
    Close,
    Home,
    Play,
    Stop,
    Copy,
    Download,
    Upload,
    Refresh,
    Swap,
    Disconnect,
    Right,
    Down,
    Settings,
    Key,
    Edit,
    Trash,
    More,
    Clock,
    Chart,
    Expand,
    Shrink,
    Star,
    Format,
    Commit,
}

impl Icon {
    fn path(self) -> &'static str {
        match self {
            Self::Commit => "M2 12H8M16 12H22M8 12a4 4 0 1 0 8 0a4 4 0 1 0 -8 0",
            Self::Columns => "M4 4H20V20H4ZM9 4V20M15 4V20",
            Self::Diagram => "M3 3H10V9H3ZM14 15H21V21H14ZM6 9V18H14M14 3H21V9H14ZM17 9V15",
            Self::Function => "M4 9H13M4 20Q8 21 9 14L10 7Q11 2 15 4M14 13L20 20M20 13L14 20",
            Self::Search => "M17 10a7 7 0 1 1-14 0a7 7 0 1 1 14 0M15 15l6 6",
            Self::Chart => "M3 3V21H21M8 16V10M13 16V5M18 16V12",
            Self::Filter => "M3 5H21M6 12H18M9 19H15",
            Self::Database => {
                "M3 6a9 3.5 0 1 0 18 0a9 3.5 0 1 0 -18 0v12a9 3.5 0 0 0 18 0V6M3 12a9 3.5 0 0 0 18 0"
            }
            Self::Table => "M3 4H21V20H3ZM3 9H21M3 14.5H21M9 9V20",
            Self::View => "M2 12Q12 -3 22 12Q12 27 2 12ZM9 12a3 3 0 1 0 6 0a3 3 0 1 0 -6 0",
            Self::Code => "M7 7L2 12L7 17M17 7L22 12L17 17M14 4L10 20",
            Self::Folder => "M2 19V5H9L12 8H20V11M2 19L5 11H22L19 19Z",
            Self::Panel => "M3 4H21V20H3ZM9 4V20",
            Self::Inspect => "M3 4H21V20H3ZM14 4V20M17 8H18M17 12H18",
            Self::Plus => "M5 12H19M12 5V19",
            Self::Close => "M6 6L18 18M6 18L18 6",
            Self::Home => "M3 11L12 3L21 11V21H15V14H9V21H3Z",
            Self::Play => "M6 4L20 12L6 20Z",
            Self::Stop => "M5 5H19V19H5Z",
            Self::Copy => "M8 8H20V21H8ZM4 16H3V3H15V4",
            Self::Download => "M12 3V15M7 10L12 15L17 10M4 16V20H20V16",
            Self::Upload => "M12 15V3M7 8L12 3L17 8M4 16V20H20V16",
            Self::Refresh => "M20 5V10H15M4 19V14H9M4 9A8 8 0 0 1 20 10M20 15A8 8 0 0 1 4 14",
            Self::Swap => "M3 7H21L17 3M21 17H3L7 21",
            Self::Disconnect => "M12 2V11M6 5A9 9 0 1 0 18 5",
            Self::Right => "M9 6L15 12L9 18",
            Self::Down => "M6 9L12 15L18 9",
            Self::Settings => "M3 7H6M10 7H21M3 17H14M18 17H21M6 5H10V9H6ZM14 15H18V19H14Z",
            Self::Key => "M14 13a5.5 5.5 0 1 0 -3 -3L3 18V21H7V18H10V17Z",
            Self::Edit => "M4 16L17 3L21 7L8 20L3 21ZM14 6L18 10",
            Self::Trash => "M3 6H21M9 6V3H15V6M6 6L7 21H17L18 6M10 10V17M14 10V17",
            Self::More => "M5 7H19M5 12H19M8 17L12 21L16 17",
            Self::Clock => "M3 12a9 9 0 1 0 18 0a9 9 0 1 0 -18 0M12 6V12L16 14",
            Self::Expand => "M3 9V3H9M15 3H21V9M21 15V21H15M9 21H3V15",
            Self::Shrink => "M9 3V9H3M21 9H15V3M15 21V15H21M3 15H9V21",
            Self::Star => "M12 3L14.8 8.7L21 9.6L16.5 14L17.6 20.2L12 17.3L6.4 20.2L7.5 14L3 9.6L9.2 8.7Z",
            Self::Format => "M4 5H20M8 10H20M8 15H16M4 20H14",
        }
    }

    pub fn draw(self, size: f32, color: impl Into<Color>) -> Svg<'static> {
        let color = color.into();
        let data = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24"><path d="{}" fill="none" stroke="white" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"#,
            self.path()
        );
        svg(svg::Handle::from_memory(data.into_bytes()))
            .width(size)
            .height(size)
            .style(move |_, _| svg::Style { color: Some(color) })
    }
}

pub fn action(icon: Icon, label: &str, message: Message) -> Button<'_, Message> {
    button(
        row![icon.draw(15.0, SOFT), text(label).size(13)]
            .spacing(7)
            .align_y(iced::Center),
    )
    .padding([6, 9])
    .style(quiet)
    .on_press(message)
}

pub fn tool(icon: Icon, hint: &'static str, message: Message) -> Element<'static, Message> {
    let button = button(icon.draw(16.0, SOFT))
        .padding(5)
        .style(quiet)
        .on_press(message);
    tooltip(button, text(hint).size(12), tooltip::Position::Bottom)
        .style(frame(RAISED, LINE))
        .padding(7)
        .gap(4)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_editor_shows_whole_rows() {
        for height in [20.0, 100.0, 237.4, 900.0] {
            let padding = fit_rows(Padding::from([14, 18]), 23.25, height);
            let rows = (height - padding.top - padding.bottom).max(0.0) / 23.25;
            assert!((rows - rows.round()).abs() < 0.001, "{rows} rows in {height}");
            assert!((14.0..14.0 + 23.25).contains(&padding.bottom));
        }
    }

    #[test]
    fn a_list_repaints_when_only_its_value_changes() {
        let border = |value| picker(&Theme::Dark, list::Status::Active, value).border;
        assert_ne!(border(Some("1  shop.db")), border(Some("2  DuckDB")));
        assert_ne!(border(None), border(Some("orders")));
        assert_eq!(border(Some("orders")), border(Some("orders")));
        let plain = list::default(&Theme::Dark, list::Status::Active).border;
        assert!((border(Some("orders")).radius.top_left - plain.radius.top_left).abs() <= 0.01);
    }

    #[test]
    fn zoom_moves_in_steps_and_ignores_unknown_values() {
        change_zoom(Zoom::In);
        assert_eq!(zoom(), 110);
        for _ in 0..20 {
            change_zoom(Zoom::In);
        }
        assert_eq!(zoom(), 200);
        for _ in 0..20 {
            change_zoom(Zoom::Out);
        }
        assert_eq!(zoom(), 80);
        change_zoom(Zoom::Reset);
        assert_eq!(zoom(), 100);
        set_zoom(125);
        assert_eq!(zoom(), 125);
        for percent in [0, 1, 126, u16::MAX] {
            set_zoom(percent);
            assert_eq!(zoom(), 100);
        }
    }

    #[test]
    fn text_is_readable_on_every_surface_in_both_themes() {
        for choice in [Appearance::Dark, Appearance::Light] {
            set_appearance(choice);
            for ink in [TEXT, SOFT, MUTED, ACCENT, ORANGE, RED, BLUE, PURPLE] {
                for surface in [BASE, PANEL, RAISED] {
                    let ratio = ink.get().relative_contrast(surface.get());
                    assert!(ratio >= 4.5, "{choice:?}: {ink} on {surface} is {ratio}");
                }
            }
            assert!(ACCENT.get().relative_contrast(TINT.get()) >= 4.5, "{choice:?}");
            assert!(TEXT.get().relative_contrast(SELECTION.get()) >= 4.5, "{choice:?}");
        }
    }

    #[test]
    fn system_choice_follows_the_system() {
        use iced::theme::Mode;
        set_system(Mode::Light);
        assert!(!is_light());
        set_appearance(Appearance::System);
        assert!(is_light());
        assert_eq!(BASE.to_string(), "#ffffff");
        // Linux desktops may have no preference.
        for mode in [Mode::Dark, Mode::None] {
            set_system(mode);
            assert!(!is_light());
        }
    }
}
