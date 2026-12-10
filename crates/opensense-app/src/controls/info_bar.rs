//! WinUI's InfoBar with an action button and content, which windows-reactor's InfoBar can't hold: built from the parts
//! and metrics of WinUI's own template (generic.xaml). Like WinUI's InfoBarPanel it puts the title, the message and the
//! button in a row when they fit, else under each other.

use windows_reactor::*;

use super::text_metrics::text_width;
use crate::notices::Severity;
use crate::theme::Theme;

/// InfoBarContentRootPadding's left, InfoBarIconMargin and its 16 px icon, InfoBarPanelMargin's right.
const ICON_COLUMN: f64 = 16.0 + 16.0 + 14.0;
const PANEL_RIGHT: f64 = 16.0;
/// WinUI's ButtonPadding (11 on each side) and border.
const BUTTON_CHROME: f64 = 24.0;
/// InfoBarCloseButtonSize and the close button's margin of 5.
const CLOSE_BUTTON: f64 = 38.0;
const CLOSE_MARGIN: f64 = 5.0;

pub struct InfoBarAction {
    pub label: String,
    pub on_click: Callback<()>,
    /// AccentButtonStyle.
    pub accent: bool,
    pub enabled: bool,
}

impl InfoBarAction {
    pub fn new(label: impl Into<String>, on_click: Callback<()>) -> Self {
        Self {
            label: label.into(),
            on_click,
            accent: false,
            enabled: true,
        }
    }

    pub fn accent(mut self) -> Self {
        self.accent = true;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// An open info bar `width` DIPs wide, not closable.
pub fn view(
    theme: Theme,
    severity: Severity,
    title: &str,
    message: &str,
    action: Option<InfoBarAction>,
    width: f64,
) -> View {
    view_with(theme, severity, title, message, action, None, None, width)
}

/// An open info bar `width` DIPs wide with `content` under its text, and a close button when `on_close` is given.
#[allow(clippy::too_many_arguments)]
pub fn view_with(
    theme: Theme,
    severity: Severity,
    title: &str,
    message: &str,
    action: Option<InfoBarAction>,
    content: Option<View>,
    on_close: Option<Callback<()>>,
    width: f64,
) -> View {
    let pick = |light: Color, dark: Color| if theme.light { light } else { dark };
    let (background, icon_background, glyph) = match severity {
        Severity::Informational => (theme.attention_background(), theme.attention, "\u{F13F}"),
        Severity::Success => (
            pick(Color::rgb(0xDF, 0xF6, 0xDD), Color::rgb(0x39, 0x3D, 0x1B)),
            theme.success(),
            "\u{F13E}",
        ),
        Severity::Warning => (
            pick(Color::rgb(0xFF, 0xF4, 0xCE), Color::rgb(0x43, 0x35, 0x19)),
            theme.caution(),
            "\u{F13C}",
        ),
        Severity::Error => (
            pick(Color::rgb(0xFD, 0xE7, 0xE9), Color::rgb(0x44, 0x27, 0x26)),
            theme.critical(),
            "\u{F13D}",
        ),
    };
    // TextFillColorInverse.
    let icon_foreground = pick(Color::rgb(0xFF, 0xFF, 0xFF), Color::argb(0xE4, 0, 0, 0));
    let icon_text = |text: &str, color: Color| {
        TextBlock::new()
            .text(text)
            .font_family("Segoe Fluent Icons")
            .font_size(16.0)
            .foreground(color)
            .vertical_alignment(VerticalAlignment::Top)
            .margin(Thickness::new(0.0, 16.0, 14.0, 16.0))
    };
    let icon = Grid::new().children((
        icon_text("\u{F136}", icon_background),
        icon_text(glyph, icon_foreground),
    ));

    let close_column = if on_close.is_some() {
        CLOSE_BUTTON + 2.0 * CLOSE_MARGIN
    } else {
        0.0
    };
    let available = width - 2.0 - ICON_COLUMN - PANEL_RIGHT - close_column;
    let button_width = action
        .as_ref()
        .map(|a| text_width(&a.label, 14.0, false) + BUTTON_CHROME);
    let row_width = text_width(title, 14.0, true)
        + if message.is_empty() {
            0.0
        } else {
            12.0 + text_width(message, 14.0, false)
        }
        + button_width.map(|w| 16.0 + w).unwrap_or(0.0);
    let items = usize::from(!title.is_empty()) + usize::from(!message.is_empty()) + usize::from(action.is_some());
    // InfoBarPanel stacks a single item too.
    let horizontal = items > 1 && row_width <= available;

    let title_block = TextBlock::new()
        .text(title)
        .font_size(14.0)
        .font_weight(FontWeight::SEMI_BOLD)
        .text_wrapping(TextWrapping::WrapWholeWords);
    let message_block = TextBlock::new()
        .text(message)
        .font_size(14.0)
        .text_wrapping(TextWrapping::WrapWholeWords);
    let button = action.map(|a| {
        Button::new()
            .content(TextBlock::new().text(a.label))
            .style(if a.accent {
                ButtonStyle::Accent
            } else {
                ButtonStyle::Default
            })
            .is_enabled(a.enabled)
            .on_click(a.on_click)
    });

    let mut parts: Vec<View> = Vec::new();
    let panel: View = if horizontal {
        let mut first = true;
        let mut left = |margin: f64| {
            let value = if first { 0.0 } else { margin };
            first = false;
            value
        };
        if !title.is_empty() {
            parts.push(title_block.margin(Thickness::new(left(0.0), 14.0, 0.0, 0.0)).into());
        }
        if !message.is_empty() {
            parts.push(message_block.margin(Thickness::new(left(12.0), 14.0, 0.0, 0.0)).into());
        }
        if let Some(button) = button {
            parts.push(
                button
                    .vertical_alignment(VerticalAlignment::Top)
                    .margin(Thickness::new(left(16.0), 8.0, 0.0, 0.0))
                    .into(),
            );
        }
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .children(parts)
            .into()
    } else {
        let mut first = true;
        let mut top = |margin: f64| {
            let value = if first { 0.0 } else { margin };
            first = false;
            value
        };
        if !title.is_empty() {
            parts.push(title_block.margin(Thickness::new(0.0, top(0.0), 0.0, 0.0)).into());
        }
        if !message.is_empty() {
            parts.push(message_block.margin(Thickness::new(0.0, top(4.0), 0.0, 0.0)).into());
        }
        if let Some(button) = button {
            parts.push(
                button
                    .horizontal_alignment(HorizontalAlignment::Left)
                    .margin(Thickness::new(0.0, top(12.0), 0.0, 0.0))
                    .into(),
            );
        }
        Border::new()
            .padding(Thickness::new(0.0, 14.0, 0.0, 18.0))
            .content(StackPanel::new().children(parts))
            .into()
    };
    let panel = Border::new()
        .grid_column(1)
        .margin(Thickness::new(0.0, 0.0, PANEL_RIGHT, 0.0))
        .content(panel);
    let mut children: Vec<View> = vec![icon.into(), panel.into()];
    if let Some(content) = content {
        children.push(
            Border::new()
                .grid_column(1)
                .grid_row(1)
                .vertical_alignment(VerticalAlignment::Center)
                .content(content)
                .into(),
        );
    }
    if let Some(on_close) = on_close {
        children.push(close_button(on_close));
    }
    let content = Grid::new()
        .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
        .rows([GridLength::Auto, GridLength::Auto])
        .min_height(48.0)
        .children(children);
    Border::new()
        .background(background)
        .border_brush(theme.card_stroke())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(4.0))
        .padding(Thickness::new(16.0, 0.0, 0.0, 0.0))
        .content(content)
        .into()
}

/// InfoBarCloseButtonStyle: a 38 px square with AppBarButton's transparent backgrounds (the same subtle fills as
/// SubtleButtonStyle) and a 16 px Cancel glyph, at the top of the last column.
fn close_button(on_close: Callback<()>) -> View {
    Button::new()
        .style(ButtonStyle::Subtle)
        .padding(Thickness::uniform(0.0))
        .content(
            TextBlock::new()
                .text("\u{E711}")
                .font_family("Segoe Fluent Icons")
                .font_size(16.0),
        )
        .on_click(on_close)
        .width(CLOSE_BUTTON)
        .height(CLOSE_BUTTON)
        .margin(Thickness::uniform(CLOSE_MARGIN))
        .vertical_alignment(VerticalAlignment::Top)
        .grid_column(2)
        .into()
}
