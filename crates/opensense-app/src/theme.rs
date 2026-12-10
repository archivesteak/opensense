//! The look the C# app had from WinUI's resources and its own Theme.xaml: WinUI's type ramp, the theme brushes windows-
//! reactor doesn't name (as fixed colours per theme), and the app's page metrics.

use windows_reactor::{
    Callback, Color, FontWeight, Grid, GridLength, HorizontalAlignment, TextBlock, TextWrapping, Thickness,
    ToggleSwitch, VerticalAlignment, View,
};

/// Page metrics from Theme.xaml.
pub const PAGE_MAX_WIDTH: f64 = 1180.0;

pub fn page_padding() -> Thickness {
    Thickness::new(36.0, 20.0, 36.0, 36.0)
}

/// The theme the window shows, for colours WinUI would have taken from its theme dictionaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub light: bool,
    /// Windows' accent in the shade WinUI's accent fill uses (AccentFillColorDefault): AccentDark1 on light,
    /// AccentLight2 on dark.
    pub accent: Color,
    /// SystemFillColorAttention: Windows' accent itself on light, AccentLight2 on dark (an informational bar's icon).
    pub attention: Color,
}

/// Windows' accent colours (UISettings), in the two shades the themes use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccentColors {
    pub base: Color,
    pub dark1: Color,
    pub light2: Color,
}

impl AccentColors {
    /// WinUI's own defaults, for when Windows can't say.
    pub const DEFAULT: Self = Self {
        base: Color::rgb(0x00, 0x78, 0xD4),
        dark1: Color::rgb(0x00, 0x5F, 0xB8),
        light2: Color::rgb(0x60, 0xCD, 0xFF),
    };

    pub fn read() -> Self {
        use windows::UI::ViewManagement::{UIColorType, UISettings};
        let read = || -> windows_core::Result<Self> {
            let settings = UISettings::new()?;
            let color = |kind| settings.GetColorValue(kind).map(|c| Color::argb(c.A, c.R, c.G, c.B));
            Ok(Self {
                base: color(UIColorType::Accent)?,
                dark1: color(UIColorType::AccentDark1)?,
                light2: color(UIColorType::AccentLight2)?,
            })
        };
        read().unwrap_or(Self::DEFAULT)
    }
}

impl Theme {
    const fn pick(self, light: Color, dark: Color) -> Color {
        if self.light { light } else { dark }
    }

    /// The colours the drawn controls use.
    pub fn palette(self) -> crate::controls::canvas::Palette {
        crate::controls::canvas::Palette {
            light: self.light,
            accent: self.accent.into(),
        }
    }

    /// AccentFillColorDisabled.
    pub const fn accent_disabled(self) -> Color {
        self.pick(Color::argb(0x37, 0, 0, 0), Color::argb(0x28, 0xFF, 0xFF, 0xFF))
    }

    /// ControlAltFillColorSecondary.
    pub const fn control_alt_secondary(self) -> Color {
        self.pick(Color::argb(0x06, 0, 0, 0), Color::argb(0x19, 0, 0, 0))
    }

    /// CardBackgroundFillColorDefault.
    pub const fn card(self) -> Color {
        self.pick(Color::argb(0xB3, 0xFF, 0xFF, 0xFF), Color::argb(0x0D, 0xFF, 0xFF, 0xFF))
    }

    /// CardStrokeColorDefault.
    pub const fn card_stroke(self) -> Color {
        self.pick(Color::argb(0x0F, 0, 0, 0), Color::argb(0x19, 0, 0, 0))
    }

    /// TextFillColorSecondary.
    pub const fn text_secondary(self) -> Color {
        self.pick(Color::argb(0x9E, 0, 0, 0), Color::argb(0xC5, 0xFF, 0xFF, 0xFF))
    }

    /// TextFillColorDisabled.
    pub const fn text_disabled(self) -> Color {
        self.pick(Color::argb(0x5C, 0, 0, 0), Color::argb(0x5D, 0xFF, 0xFF, 0xFF))
    }

    /// ControlFillColorDefault.
    pub const fn control_fill(self) -> Color {
        self.pick(Color::argb(0xB3, 0xFF, 0xFF, 0xFF), Color::argb(0x0F, 0xFF, 0xFF, 0xFF))
    }

    /// ControlStrokeColorDefault.
    pub const fn control_stroke(self) -> Color {
        self.pick(Color::argb(0x0F, 0, 0, 0), Color::argb(0x12, 0xFF, 0xFF, 0xFF))
    }

    /// SystemFillColorCaution.
    pub const fn caution(self) -> Color {
        self.pick(Color::rgb(0x9D, 0x5D, 0x00), Color::rgb(0xFC, 0xE1, 0x00))
    }

    /// SystemFillColorCritical.
    pub const fn critical(self) -> Color {
        self.pick(Color::rgb(0xC4, 0x2B, 0x1C), Color::rgb(0xFF, 0x99, 0xA4))
    }

    /// SystemFillColorSuccess.
    pub const fn success(self) -> Color {
        self.pick(Color::rgb(0x0F, 0x7B, 0x0F), Color::rgb(0x6C, 0xCB, 0x5F))
    }

    /// ControlStrongFillColorDefault: a slider's tick marks.
    pub const fn control_strong_fill(self) -> Color {
        self.pick(Color::argb(0x72, 0, 0, 0), Color::argb(0x8B, 0xFF, 0xFF, 0xFF))
    }

    /// The info bar backgrounds (SystemFillColor…BackgroundBrush).
    pub const fn attention_background(self) -> Color {
        self.pick(Color::argb(0x80, 0xF6, 0xF6, 0xF6), Color::argb(0x08, 0xFF, 0xFF, 0xFF))
    }
}

/// The app's CardStyle: a card's fill and outline, 8 px corners (OverlayCornerRadius), 20 px inside.
pub fn card(theme: Theme) -> windows_reactor::Border {
    windows_reactor::Border::new()
        .background(theme.card())
        .border_brush(theme.card_stroke())
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(windows_reactor::CornerRadius::uniform(8.0))
        .padding(Thickness::uniform(20.0))
}

/// A toggle switch as the C# app's settings cards showed it: WinUI's On/Off text before the switch (the app's
/// ToggleSwitch style, winui/toggle_switch.xaml), 36 high with the switch in the middle (the toolkit's
/// RightAlignedCompactToggleSwitchStyle), which sets the height of a card without a description.
pub fn toggle(is_on: bool) -> ToggleSwitch {
    ToggleSwitch::new()
        .is_on(is_on)
        .horizontal_alignment(HorizontalAlignment::Right)
        .height(36.0)
}

/// A toggle switch without On/Off text, placed as WinUI's own style placed it: in rows of 10, the switch and 10 (rows,
/// not margins, so it rounds to the same pixels), 12 px after the switch. MinHeight and MinWidth move its knobs to
/// where WinUI's style has them (see winui/toggle_switch.xaml).
pub fn bare_toggle(is_on: bool, on_toggled: Callback<bool>) -> View {
    let switch = ToggleSwitch::new()
        .is_on(is_on)
        .on_content(TextBlock::new())
        .off_content(TextBlock::new())
        .min_height(1.5)
        .min_width(0.5)
        .margin(Thickness::new(0.0, 0.0, 12.0, 0.0))
        .grid_row(1)
        .on_toggled(on_toggled);
    Grid::new()
        .rows([GridLength::Pixel(10.0), GridLength::Auto, GridLength::Pixel(10.0)])
        .horizontal_alignment(HorizontalAlignment::Right)
        .vertical_alignment(VerticalAlignment::Center)
        .children((switch,))
        .into()
}

/// A text block in one of WinUI's type-ramp styles. Their WinUI styles set no line height (the font's own), unlike
/// the Fluent type ramp's published 16/20/28/36.
pub fn text(value: impl AsRef<str>, size: f64, weight: FontWeight) -> TextBlock {
    TextBlock::new().text(value).font_size(size).font_weight(weight)
}

/// CaptionTextBlockStyle: 12 px.
pub fn caption(value: impl AsRef<str>) -> TextBlock {
    text(value, 12.0, FontWeight::NORMAL).text_wrapping(TextWrapping::Wrap)
}

/// The app's CaptionMutedStyle: a caption in the secondary text colour.
pub fn caption_muted(value: impl AsRef<str>, theme: Theme) -> TextBlock {
    caption(value).foreground(theme.text_secondary())
}

/// BodyTextBlockStyle: 14 px, wrapping.
pub fn body(value: impl AsRef<str>) -> TextBlock {
    text(value, 14.0, FontWeight::NORMAL).text_wrapping(TextWrapping::Wrap)
}

/// BodyStrongTextBlockStyle.
pub fn body_strong(value: impl AsRef<str>) -> TextBlock {
    text(value, 14.0, FontWeight::SEMI_BOLD).text_wrapping(TextWrapping::Wrap)
}

/// SubtitleTextBlockStyle: 20 px semibold, its first letter's side bearing trimmed.
pub fn subtitle(value: impl AsRef<str>) -> TextBlock {
    let bearing = leading_bearing(value.as_ref(), 20.0);
    text(value, 20.0, FontWeight::SEMI_BOLD)
        .text_wrapping(TextWrapping::Wrap)
        .margin(Thickness::new(-bearing, 0.0, 0.0, 0.0))
}

/// The app's PageTitleStyle: TitleTextBlockStyle (28 px semibold, its first letter's side bearing trimmed) with 4 px
/// below.
pub fn page_title(value: impl AsRef<str>) -> TextBlock {
    let bearing = leading_bearing(value.as_ref(), 28.0);
    text(value, 28.0, FontWeight::SEMI_BOLD).margin(Thickness::new(-bearing, 0.0, 0.0, 4.0))
}

/// How far the first letter of `text` starts after the text's edge, in semibold Segoe UI Variable Display at `size`:
/// what WinUI's title styles trim (OpticalMarginAlignment TrimSideBearings, which windows-reactor doesn't set). 0 for a
/// letter the font doesn't have (another font draws it).
fn leading_bearing(text: &str, size: f64) -> f64 {
    use std::collections::HashMap;
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_METRICS, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_GLYPH_METRICS, DWriteCreateFactory, IDWriteFactory, IDWriteFontFace,
    };
    thread_local! {
        static FACE: Option<IDWriteFontFace> = unsafe {
            (|| -> windows_core::Result<IDWriteFontFace> {
                let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
                let mut collection = None;
                factory.GetSystemFontCollection(&mut collection, false)?;
                let collection = collection.ok_or_else(|| windows_core::Error::from(windows::Win32::Foundation::E_FAIL))?;
                let (mut index, mut exists) = (0, windows_core::BOOL::default());
                collection.FindFamilyName(windows_core::w!("Segoe UI Variable Display"), &mut index, &mut exists)?;
                if !exists.as_bool() {
                    return Err(windows::Win32::Foundation::E_FAIL.into());
                }
                collection
                    .GetFontFamily(index)?
                    .GetFirstMatchingFont(DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL)?
                    .CreateFontFace()
            })()
            .ok()
        };
        static BEARINGS: std::cell::RefCell<HashMap<char, f64>> = std::cell::RefCell::new(HashMap::new());
    }
    let Some(first) = text.chars().next() else { return 0.0 };
    let per_em = BEARINGS.with(|bearings| {
        *bearings.borrow_mut().entry(first).or_insert_with(|| {
            FACE.with(|face| {
                let Some(face) = face else { return 0.0 };
                unsafe {
                    let mut glyph = 0u16;
                    if face.GetGlyphIndices(&(first as u32), 1, &mut glyph).is_err() || glyph == 0 {
                        return 0.0;
                    }
                    let mut metrics = DWRITE_GLYPH_METRICS::default();
                    let mut font = DWRITE_FONT_METRICS::default();
                    if face.GetDesignGlyphMetrics(&glyph, 1, &mut metrics, false).is_err() {
                        return 0.0;
                    }
                    face.GetMetrics(&mut font);
                    f64::from(metrics.leftSideBearing) / f64::from(font.designUnitsPerEm.max(1))
                }
            })
        })
    });
    // A letter reaching left of its origin isn't moved the other way.
    (per_em * size).max(0.0)
}

/// The app's SectionHeaderStyle: body strong, 24 px above and 8 below.
pub fn section_header(value: impl AsRef<str>) -> TextBlock {
    body_strong(value).margin(Thickness::new(1.0, 24.0, 0.0, 8.0))
}

/// The app's BigNumberStyle.
pub fn big_number(value: impl AsRef<str>) -> TextBlock {
    TextBlock::new()
        .text(value)
        .font_size(44.0)
        .font_weight(FontWeight::SEMI_BOLD)
        .font_family("Segoe UI Variable Display")
        .character_spacing(-20)
}

/// The app's TileValueStyle.
pub fn tile_value(value: impl AsRef<str>) -> TextBlock {
    TextBlock::new()
        .text(value)
        .font_size(32.0)
        .font_weight(FontWeight::SEMI_BOLD)
        .font_family("Segoe UI Variable Display")
        .character_spacing(-10)
        .line_height(40.0)
}
