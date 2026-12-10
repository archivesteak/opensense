//! The Community Toolkit's SettingsCard as the C# app showed it: an icon, a header with a description under it, and the
//! card's control on the right; on a narrow card the control goes under the text.

use windows_reactor::*;

use crate::theme::Theme;

/// Under this width the control goes under the text (the toolkit's SettingsCardWrapThreshold).
const WRAP_THRESHOLD: f64 = 476.0;
const PADDING: f64 = 16.0;
const MIN_HEIGHT: f64 = 68.0;
/// A row's height in a settings expander (the toolkit's DefaultSettingsExpanderItemStyle).
const ITEM_MIN_HEIGHT: f64 = 52.0;
const ICON_SIZE: f64 = 20.0;

enum Icon {
    Glyph(String),
    Drawn(View),
}

/// Where the card's control goes (the toolkit's ContentAlignment).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ContentAlignment {
    /// On the right, or under the text on a narrow card.
    Right,
    /// In place of the text, at its left.
    Left,
    /// Under the text, as wide as it.
    Vertical,
}

pub struct SettingsCard {
    icon: Option<Icon>,
    header: String,
    description: Option<String>,
    content: Option<View>,
    alignment: ContentAlignment,
    enabled: bool,
}

impl SettingsCard {
    /// A card with a Segoe Fluent Icons glyph.
    pub fn new(glyph: &str, header: impl Into<String>) -> Self {
        Self::make(Some(Icon::Glyph(glyph.into())), header.into())
    }

    /// A card whose icon is drawn some other way (a path).
    pub fn with_icon(icon: impl Into<View>, header: impl Into<String>) -> Self {
        Self::make(Some(Icon::Drawn(icon.into())), header.into())
    }

    /// A card without an icon.
    pub fn plain(header: impl Into<String>) -> Self {
        Self::make(None, header.into())
    }

    fn make(icon: Option<Icon>, header: String) -> Self {
        Self {
            icon,
            header,
            description: None,
            content: None,
            alignment: ContentAlignment::Right,
            enabled: true,
        }
    }

    pub fn content_alignment(mut self, alignment: ContentAlignment) -> Self {
        self.alignment = alignment;
        self
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        let description = description.into();
        self.description = (!description.is_empty()).then_some(description);
        self
    }

    /// A disabled card greys its icon and text (the control it holds is disabled by whoever makes it).
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn content(mut self, content: impl Into<View>) -> Self {
        self.content = Some(content.into());
        self
    }

    /// The card at `width` (DIPs, its whole width).
    pub fn view(self, theme: Theme, width: f64) -> View {
        let grid = self.layout(theme, width, MIN_HEIGHT - 2.0 * PADDING - 2.0);
        Border::new()
            .background(theme.card())
            .border_brush(theme.card_stroke())
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(CornerRadius::uniform(4.0))
            .padding(Thickness::uniform(PADDING))
            .content(grid)
            .into()
    }

    /// The card as a row of a settings expander (the toolkit's SettingsExpanderItemStyle): no corners, a line above,
    /// indented past the expander's icon. `width`: the row's whole width.
    pub fn item_view(self, theme: Theme, width: f64) -> View {
        let padding = Thickness::new(58.0, 8.0, 44.0, 8.0);
        let grid = self.layout(theme, width, ITEM_MIN_HEIGHT - padding.top - padding.bottom - 1.0);
        Border::new()
            .background(theme.card())
            .border_brush(theme.card_stroke())
            .border_thickness(Thickness::new(0.0, 1.0, 0.0, 0.0))
            .padding(padding)
            .content(grid)
            .into()
    }

    /// The icon, the text and the control, laid out for a card `width` wide whose content is at least `min_height`.
    pub fn layout(self, theme: Theme, width: f64, min_height: f64) -> Grid {
        // Left-aligned content takes the place of the icon and the text, which the toolkit hides.
        let left = self.alignment == ContentAlignment::Left;
        let icon = if left { None } else { self.icon };
        let has_icon = icon.is_some();
        let wrap = width < WRAP_THRESHOLD;
        // The toolkit hides a header it wasn't given.
        let has_text = !left && (!self.header.is_empty() || self.description.is_some());
        // The toolkit shows them as plain content: natural line heights, not the type ramp's.
        let mut header = TextBlock::new()
            .text(&self.header)
            .font_size(14.0)
            .text_wrapping(TextWrapping::Wrap);
        if !self.enabled {
            header = header.foreground(theme.text_disabled());
        }
        let mut text: Vec<View> = Vec::new();
        if !self.header.is_empty() {
            text.push(header.into());
        }
        if let Some(description) = &self.description {
            text.push(
                TextBlock::new()
                    .text(description)
                    .font_size(12.0)
                    .foreground(if self.enabled {
                        theme.text_secondary()
                    } else {
                        theme.text_disabled()
                    })
                    .text_wrapping(TextWrapping::Wrap)
                    .into(),
            );
        }
        let text = StackPanel::new()
            .vertical_alignment(VerticalAlignment::Center)
            .grid_column(1)
            .children(text);
        let mut children: Vec<View> = Vec::new();
        if let Some(icon) = icon {
            let icon: View = match icon {
                Icon::Glyph(glyph) => {
                    let icon = FontIcon::new().glyph(glyph).font_size(ICON_SIZE);
                    if self.enabled {
                        icon.into()
                    } else {
                        icon.foreground(theme.text_disabled()).into()
                    }
                }
                Icon::Drawn(view) => view,
            };
            // The toolkit's SettingsCardHeaderIconMargin.
            children.push(
                Border::new()
                    .width(ICON_SIZE)
                    .height(ICON_SIZE)
                    .margin(Thickness::new(2.0, 0.0, 20.0, 0.0))
                    .vertical_alignment(VerticalAlignment::Center)
                    .content(icon)
                    .into(),
            );
        }
        if has_text {
            children.push(text.into());
        }
        if let Some(content) = self.content {
            let holder = Border::new().content(content);
            // As the toolkit's Left and Vertical states have it: in the lower row, which takes only the content's
            // height, so a single line sits low in the card.
            children.push(if self.alignment == ContentAlignment::Left {
                holder
                    .grid_row(1)
                    .grid_column(1)
                    .horizontal_alignment(HorizontalAlignment::Left)
                    .into()
            } else if self.alignment == ContentAlignment::Vertical {
                holder.grid_row(1).grid_column(1).into()
            } else if wrap {
                holder
                    .grid_row(1)
                    .grid_column(if has_icon { 1 } else { 0 })
                    .grid_column_span(if has_icon { 1 } else { 2 })
                    .horizontal_alignment(HorizontalAlignment::Left)
                    .margin(Thickness::new(0.0, 8.0, 0.0, 0.0))
                    .into()
            } else {
                holder
                    .grid_column(2)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .vertical_alignment(VerticalAlignment::Center)
                    .margin(Thickness::new(24.0, 0.0, 0.0, 0.0))
                    .into()
            });
        }
        Grid::new()
            .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
            .rows([GridLength::STAR, GridLength::Auto])
            .min_height(min_height)
            .children(children)
    }
}
