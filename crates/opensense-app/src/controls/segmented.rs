//! The Windows Community Toolkit's `Segmented` control as the C# app showed it (its default style): segments in a
//! tinted, outlined strip; the selected one raised like a button, with a short accent pill under its text. Each segment
//! is a WinUI button (subtle until selected), so focus, keyboard and screen readers work as with any button.

use windows_reactor::{
    Border, Button, ButtonStyle, Callback, CornerRadius, FontIcon, Grid, GridLength, HorizontalAlignment, Orientation,
    ResourceOverrides, StackPanel, TextBlock, Thickness, VerticalAlignment, View,
};

use crate::theme::Theme;

/// A segment: its text, and optionally a Segoe Fluent Icons glyph before it.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub text: String,
    pub glyph: Option<&'static str>,
}

impl Segment {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            glyph: None,
        }
    }

    pub fn with_glyph(text: impl Into<String>, glyph: &'static str) -> Self {
        Self {
            text: text.into(),
            glyph: Some(glyph),
        }
    }
}

pub struct Segmented<'a> {
    pub segments: &'a [Segment],
    pub selected: Option<usize>,
    pub enabled: bool,
    /// Segments share the width equally (the toolkit's EqualPanel when stretched); else each is as wide as its text.
    pub stretch: bool,
    pub theme: Theme,
}

impl Segmented<'_> {
    pub fn view(self, on_select: impl Fn(usize) -> Callback<()>) -> View {
        let count = self.segments.len();
        let theme = self.theme;
        let items: Vec<View> = self
            .segments
            .iter()
            .enumerate()
            .map(|(i, segment)| {
                let selected = self.selected == Some(i);
                let mut item = segment_button(segment, selected, self.enabled, theme).on_click(on_select(i));
                if self.stretch {
                    item = item
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .grid_column(i as i32);
                }
                item.into()
            })
            .collect();
        // The segments cover the strip's outline (the selected one's edge replaces it), as the toolkit's do.
        let outside = Thickness::uniform(-1.0);
        let strip: View = if self.stretch {
            Grid::new()
                .columns(vec![GridLength::STAR; count.max(1)])
                .margin(outside)
                .children(items)
                .into()
        } else {
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .margin(outside)
                .children(items)
                .into()
        };
        let mut border = Border::new()
            .background(theme.control_alt_secondary())
            .border_brush(theme.control_stroke())
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(CornerRadius::uniform(4.0))
            .content(strip);
        border = if self.stretch {
            border.horizontal_alignment(HorizontalAlignment::Stretch)
        } else {
            border.horizontal_alignment(HorizontalAlignment::Left)
        };
        border.into()
    }
}

fn segment_button(segment: &Segment, selected: bool, enabled: bool, theme: Theme) -> Button {
    // The text's column: the pill sits under the text, not under icon and text (the toolkit puts it in the text's
    // column).
    let column = i32::from(segment.glyph.is_some());
    let text = TextBlock::new()
        .text(&segment.text)
        .vertical_alignment(VerticalAlignment::Center)
        .grid_column(column);
    // 20 px wide at 115 % and its foot on the bottom edge, measured on the C# app (the bottom padding below lifts the
    // text, not the pill).
    let pill = Border::new()
        .width(17.4)
        .height(3.0)
        .margin(Thickness::new(0.0, 0.0, 0.0, -1.0))
        .corner_radius(CornerRadius::uniform(1.5))
        .background(if enabled { theme.accent } else { theme.accent_disabled() })
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Bottom)
        .opacity(if selected { 1.0 } else { 0.0 })
        .grid_column(column);
    let body = match segment.glyph {
        Some(glyph) => Grid::new()
            .columns([GridLength::Auto, GridLength::Auto])
            .column_spacing(6.0)
            .children((
                FontIcon::new()
                    .glyph(glyph)
                    .font_size(16.0)
                    .vertical_alignment(VerticalAlignment::Center),
                text,
                pill,
            )),
        None => Grid::new().children((text, pill)),
    };
    // 32 high with its edge; the text centred 1 px above the middle, as on the C# app.
    let button = Button::new()
        .content(body)
        .padding(Thickness::new(12.0, 0.0, 12.0, 1.0))
        .vertical_content_alignment(VerticalAlignment::Stretch)
        .height(32.0)
        .is_enabled(enabled);
    if selected {
        // Raised like a button; the pointer doesn't change it.
        button.resource_overrides(
            ResourceOverrides::new()
                .set("ButtonBackgroundPointerOver", theme.control_fill())
                .set("ButtonBackgroundPressed", theme.control_fill()),
        )
    } else {
        button.style(ButtonStyle::Subtle)
    }
}
