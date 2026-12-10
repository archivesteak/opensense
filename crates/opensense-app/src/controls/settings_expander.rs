//! The Community Toolkit's SettingsExpander as the C# app showed it: a settings card as the header of WinUI's Expander,
//! and under it an optional header part, rows of settings cards (each with a line above, indented past the icon) and an
//! optional footer.

use windows_reactor::*;

use super::settings_card::SettingsCard;
use crate::theme::Theme;

/// The header card's padding (the toolkit's SettingsExpanderHeaderPadding); WinUI's header button adds its own 16 on the
/// left (ExpanderHeaderPadding, a static resource).
const HEADER_PADDING: Thickness = Thickness {
    left: 0.0,
    top: 16.0,
    right: 4.0,
    bottom: 16.0,
};
/// The toolkit's chevron margin (WinUI's ExpanderChevronMargin is 20,0,8,0).
const CHEVRON_MARGIN: Thickness = Thickness {
    left: 0.0,
    top: 0.0,
    right: 8.0,
    bottom: 0.0,
};
/// The chevron with its margin and button.
const CHEVRON: f64 = 32.0 + 8.0;
/// The header's height without a description (SettingsCardMinHeight).
const MIN_HEIGHT: f64 = 68.0;
/// WinUI's content padding (ExpanderContentPadding, a static resource), which the toolkit's template replaces.
const CONTENT_PADDING: f64 = 16.0;

pub struct SettingsExpander {
    card: SettingsCard,
    expanded: Option<bool>,
    on_expanded: Option<Callback<bool>>,
    items_header: Vec<View>,
    items: Vec<KeyedView>,
    items_footer: Option<View>,
}

impl SettingsExpander {
    /// `card`: the header's icon, text and control.
    pub fn new(card: SettingsCard) -> Self {
        Self {
            card,
            expanded: None,
            on_expanded: None,
            items_header: Vec::new(),
            items: Vec::new(),
            items_footer: None,
        }
    }

    /// Open or closed as the model says; left to the control when never set.
    pub fn expanded(mut self, expanded: bool, changed: Callback<bool>) -> Self {
        self.expanded = Some(expanded);
        self.on_expanded = Some(changed);
        self
    }

    /// What goes above the rows (the toolkit's ItemsHeader).
    pub fn items_header(mut self, views: Vec<View>) -> Self {
        self.items_header = views;
        self
    }

    /// The rows, each keyed, made with [`SettingsCard::item_view`] at [`Self::item_width`].
    pub fn items(mut self, items: Vec<KeyedView>) -> Self {
        self.items = items;
        self
    }

    /// What goes under the rows (the toolkit's ItemsFooter).
    pub fn items_footer(mut self, view: impl Into<View>) -> Self {
        self.items_footer = Some(view.into());
        self
    }

    /// A row's width in an expander `width` wide.
    pub fn item_width(width: f64) -> f64 {
        width - 2.0
    }

    pub fn view(self, theme: Theme, width: f64) -> View {
        let header_width = width - 2.0 - CONTENT_PADDING - CHEVRON;
        let header = Border::new().padding(HEADER_PADDING).content(self.card.layout(
            theme,
            header_width,
            MIN_HEIGHT - HEADER_PADDING.top - HEADER_PADDING.bottom - 2.0,
        ));

        let mut parts: Vec<KeyedView> = Vec::new();
        if !self.items_header.is_empty() {
            parts.push(KeyedView::new("header", StackPanel::new().children(self.items_header)));
        }
        parts.extend(self.items);
        if let Some(footer) = self.items_footer {
            parts.push(KeyedView::new("footer", footer));
        }
        // The toolkit's content has no padding of its own: WinUI's is taken back. Its first card's top edge lies on the
        // header's bottom edge (measured on the C# app: one line between them, not two).
        let content = StackPanel::new()
            .margin(Thickness::new(
                -CONTENT_PADDING,
                -CONTENT_PADDING - 1.0,
                -CONTENT_PADDING,
                -CONTENT_PADDING,
            ))
            .keyed_children(parts);

        // The toolkit's content has no fill of its own: its rows and cards bring theirs.
        let resources = ResourceOverrides::new()
            .set("ExpanderChevronMargin", CHEVRON_MARGIN)
            .set("ExpanderContentBackground", Color::argb(0, 0, 0, 0));
        let mut expander = Expander::new()
            .resource_overrides(resources)
            .header(header)
            .content(content)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .horizontal_content_alignment(HorizontalAlignment::Stretch);
        if let Some(expanded) = self.expanded {
            expander = expander.is_expanded(expanded);
        }
        if let Some(changed) = self.on_expanded {
            expander = expander.on_is_expanded_changed(changed);
        }
        expander.into()
    }
}
