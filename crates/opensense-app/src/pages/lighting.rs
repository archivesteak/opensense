//! The Lighting page (C#'s `LightingPage`): one light at a time, its preview and brightness, then its static colours,
//! effect or colour per key.

use std::rc::Rc;

use opensense_contract::hardware::RgbColor;
use opensense_contract::lighting::LightingBackendKind;
use windows_reactor::*;

use crate::app::{LightingMsg, Model, Msg, Page};
use crate::controls::canvas::{Canvas, CanvasInput};
use crate::controls::keyboard_preview::{KeyboardPreview, KeyboardPreviewInput};
use crate::controls::lighting_preview::{self, ColorRim, LightBarPicture, LightLook, LogoPicture};
use crate::controls::per_key_keyboard::{KeyPick, PerKeyInput, PerKeyKeyboard};
use crate::controls::segmented::{Segment, Segmented};
use crate::controls::slider_ticks;
use crate::localization as l10n;
use crate::shell::window::MainWindow;
use crate::theme::{self, Theme};
use crate::viewmodels::lighting::{KeyGroup, LAYOUTS, LightingMode, LightingViewModel, SWATCHES};

/// Where a swatch's colour goes.
#[derive(Clone, Copy)]
enum SwatchTarget {
    AllZones,
    Effect,
    Keys,
}

pub fn view(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> Vec<View> {
    let vm = &model.lighting;
    let mut children: Vec<View> = vec![theme::page_title(l10n::get("Lighting_Title/Text")).into()];
    if vm.has_several_devices() {
        children.push(device_bar(vm, cx));
    }
    children.push(preview_card(model, theme, cx));
    if vm.has_modes() {
        children.push(mode_switch(vm, theme, cx));
    }
    if vm.is_per_key() {
        children.push(per_key_card(vm, theme, cx));
    }
    if vm.is_static() {
        children.push(static_zones(model, theme, cx));
    }
    if vm.is_effect() {
        children.push(effects(vm, theme, cx));
    }
    children
}

/// One light at a time: a selector bar of their names.
fn device_bar(vm: &LightingViewModel, cx: &mut ViewContext<MainWindow>) -> View {
    let names: Rc<[String]> = vm.device_names.clone().into();
    let items: Vec<View> = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            SelectorBarItem::new()
                .text(name)
                .is_selected(vm.device_index == Some(i))
                .into()
        })
        .collect();
    let current = vm.device_index.unwrap_or(0);
    SelectorBar::new()
        .margin(Thickness::new(-12.0, -8.0, 0.0, 0.0))
        .items(items)
        .on_selected_text_changed(crate::app::sync_callback(cx, move |text: Option<Rc<str>>| {
            let index = text
                .and_then(|text| names.iter().position(|n| **n == *text))
                .unwrap_or(current);
            Msg::Lighting(LightingMsg::Device(index))
        }))
        .into()
}

/// The light's preview, its brightness, and "apply to all lights".
fn preview_card(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let vm = &model.lighting;
    let palette = theme.palette();
    let look = LightLook::of(vm);
    let key = vm.device().map(|d| d.id.clone()).unwrap_or_default();
    let mut parts: Vec<View> = Vec::new();
    if vm.is_keyboard() {
        let input = KeyboardPreviewInput {
            look: look.clone(),
            layout: vm.layout(),
            settings: vm.current(),
            animated: vm
                .device()
                .is_some_and(|d| d.backend == LightingBackendKind::EcKeyboard),
            revision: vm.preview_revision,
            shown: model.window_visible,
            palette,
            on_shown: cx.callback(|()| Msg::Lighting(LightingMsg::ShowZones)),
        };
        parts.push(
            Border::new()
                .height(230.0)
                .content(component::<KeyboardPreview>(format!("kb-{key}"), input))
                .into(),
        );
    }
    if vm.is_light_bar() {
        let canvas = CanvasInput::new(LightBarPicture(look.clone()), palette);
        parts.push(
            Border::new()
                .height(120.0)
                .content(component::<Canvas<LightBarPicture>>(format!("bar-{key}"), canvas))
                .into(),
        );
    }
    if vm.is_logo() {
        let canvas = CanvasInput::new(LogoPicture(look.clone()), palette);
        parts.push(
            Border::new()
                .height(180.0)
                .content(component::<Canvas<LogoPicture>>(format!("logo-{key}"), canvas))
                .into(),
        );
    }
    // Keyboards with a light per key: the preview is also where keys are picked.
    if vm.has_keys() {
        let input = PerKeyInput {
            keys: vm.device().map(|d| d.keys.clone()).unwrap_or_default(),
            layout: vm.layout(),
            per_key: vm.is_per_key(),
            key_colors: vm
                .device()
                .map(|d| {
                    d.keys
                        .iter()
                        .filter_map(|k| Some((k.clone(), lighting_preview::color(vm.key_color(k)?))))
                        .collect()
                })
                .unwrap_or_default(),
            selected: vm
                .device()
                .map(|d| d.keys.iter().filter(|k| vm.is_key_selected(k)).cloned().collect())
                .unwrap_or_default(),
            look,
            palette,
            on_pick: cx.callback(|pick: KeyPick| Msg::Lighting(LightingMsg::Pick(pick))),
        };
        parts.push(
            Border::new()
                .height(260.0)
                .content(component::<PerKeyKeyboard>(format!("keys-{key}"), input))
                .into(),
        );
    }
    let segments: Vec<Segment> = vm.brightness_names.iter().map(Segment::text).collect();
    let brightness = Segmented {
        segments: &segments,
        selected: Some(vm.brightness_index),
        enabled: true,
        stretch: true,
        theme,
    }
    .view(|i| cx.message(Msg::Lighting(LightingMsg::Brightness(i))));
    parts.push(
        Grid::new()
            .columns([GridLength::Auto, GridLength::STAR])
            .column_spacing(16.0)
            .children((
                FontIcon::new()
                    .glyph("\u{E706}")
                    .vertical_alignment(VerticalAlignment::Center),
                Border::new().grid_column(1).content(brightness),
            ))
            .into(),
    );
    if vm.has_several_devices() {
        parts.push(
            Button::new()
                .content(TextBlock::new().text(l10n::get("Lighting_ApplyToAll/Content")))
                .horizontal_alignment(HorizontalAlignment::Right)
                .on_click(cx.message(Msg::Lighting(LightingMsg::ApplyToAll)))
                .into(),
        );
    }
    theme::card(theme)
        .padding(Thickness::uniform(24.0))
        .content(StackPanel::new().spacing(20.0).children(parts))
        .into()
}

/// Static colours, an effect, or a colour per key.
fn mode_switch(vm: &LightingViewModel, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let mut modes = vec![(
        LightingMode::Static,
        Segment::with_glyph(l10n::get("Lighting_Static/Content"), "\u{E790}"),
    )];
    if vm.has_effects {
        modes.push((
            LightingMode::Effect,
            Segment::with_glyph(l10n::get("Lighting_Effect/Content"), "\u{E945}"),
        ));
    }
    if vm.has_per_key {
        modes.push((
            LightingMode::PerKey,
            Segment::with_glyph(l10n::get("Lighting_PerKey/Content"), "\u{E765}"),
        ));
    }
    let segments: Vec<Segment> = modes.iter().map(|(_, s)| s.clone()).collect();
    let selected = modes.iter().position(|(mode, _)| *mode == vm.mode);
    Segmented {
        segments: &segments,
        selected,
        enabled: true,
        stretch: true,
        theme,
    }
    .view(|i| cx.message(Msg::Lighting(LightingMsg::Mode(modes[i].0))))
}

/// A colour per key: which keys, and their colour.
fn per_key_card(vm: &LightingViewModel, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let select = |key: &str, group: KeyGroup, cx: &mut ViewContext<MainWindow>| -> View {
        Button::new()
            .content(TextBlock::new().text(l10n::get(key)))
            .on_click(cx.message(Msg::Lighting(LightingMsg::SelectKeys(group))))
            .into()
    };
    let buttons: Vec<View> = vec![
        select("Lighting_SelectWasd/Content", KeyGroup::Wasd, cx),
        select("Lighting_SelectArrows/Content", KeyGroup::Arrows, cx),
        select("Lighting_SelectFunctionKeys/Content", KeyGroup::Functions, cx),
        select("Lighting_SelectNumbers/Content", KeyGroup::Numbers, cx),
        select("Lighting_SelectAll/Content", KeyGroup::All, cx),
        Button::new()
            .content(TextBlock::new().text(l10n::get("Lighting_SelectNone/Content")))
            .is_enabled(vm.has_selection())
            .on_click(cx.message(Msg::Lighting(LightingMsg::Pick(KeyPick::Clear))))
            .into(),
    ];
    let mut colors = vec![swatches(SwatchTarget::Keys, theme, cx)];
    colors.push(any_color(
        vm.keys_color,
        crate::app::sync_callback(cx, |c: Color| Msg::Lighting(LightingMsg::KeysColor(rgb(c)))),
    ));
    colors.push(
        Button::new()
            .content(TextBlock::new().text(l10n::get("Lighting_TurnOffKeys/Content")))
            .on_click(cx.message(Msg::Lighting(LightingMsg::TurnOffKeys)))
            .into(),
    );
    let mut parts: Vec<View> = vec![
        theme::caption_muted(l10n::get("Lighting_PerKeyHint/Text"), theme)
            .text_wrapping(TextWrapping::Wrap)
            .into(),
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .children(buttons)
            .into(),
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(10.0)
            .children(colors)
            .into(),
    ];
    if vm.layout_choice() {
        let names: Vec<String> = LAYOUTS
            .iter()
            .map(|&l| crate::localization::names::layout(l).to_owned())
            .collect();
        let current = vm.layout_index;
        parts.push(
            ComboBox::new()
                .header(TextBlock::new().text(l10n::get("Lighting_Layout/Header")))
                .items_source(names)
                .selected_index(Some(current))
                .min_width(220.0)
                .horizontal_alignment(HorizontalAlignment::Left)
                .on_selection_changed(crate::app::sync_callback(cx, move |index: Option<usize>| {
                    Msg::Lighting(LightingMsg::Layout(index.unwrap_or(current)))
                }))
                .into(),
        );
    }
    theme::card(theme)
        .content(StackPanel::new().spacing(14.0).children(parts))
        .into()
}

/// Static colours: a card per zone (where the light has zones), and one colour for all.
fn static_zones(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let vm = &model.lighting;
    let mut parts: Vec<View> = Vec::new();
    if vm.has_zones {
        let cards: Vec<View> = vm.zones.iter().map(|zone| zone_card(zone, theme, cx)).collect();
        parts.push(zone_grid(cards, model.page_width()));
    }
    let mut colors = vec![swatches(SwatchTarget::AllZones, theme, cx)];
    colors.push(any_color(
        vm.all_zones_color,
        crate::app::sync_callback(cx, |c: Color| Msg::Lighting(LightingMsg::AllZonesColor(rgb(c)))),
    ));
    let mut card: Vec<View> = Vec::new();
    if vm.has_zones {
        card.push(theme::body_strong(l10n::get("Lighting_AllZones/Text")).into());
    }
    if vm.is_single_color() {
        card.push(theme::body_strong(l10n::get("Lighting_Color/Text")).into());
    }
    card.push(
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(10.0)
            .children(colors)
            .into(),
    );
    parts.push(
        theme::card(theme)
            .content(StackPanel::new().spacing(10.0).children(card))
            .into(),
    );
    StackPanel::new().spacing(16.0).children(parts).into()
}

/// The zones' cards as WinUI's UniformGridLayout placed them: as many 200-wide columns as fit, no more than zones,
/// stretched to the width.
fn zone_grid(cards: Vec<View>, width: f64) -> View {
    const MIN_WIDTH: f64 = 200.0;
    const SPACING: f64 = 12.0;
    let fit = ((width + SPACING) / (MIN_WIDTH + SPACING)).floor().max(1.0) as usize;
    let columns = fit.min(cards.len().max(1));
    let rows = cards.len().div_ceil(columns);
    let children: Vec<KeyedView> = cards
        .into_iter()
        .enumerate()
        .map(|(i, card)| {
            keyed(
                format!("zone-{i}"),
                Border::new()
                    .grid_row((i / columns) as i32)
                    .grid_column((i % columns) as i32)
                    .content(card),
            )
        })
        .collect();
    Grid::new()
        .columns(vec![GridLength::STAR; columns])
        .rows(vec![GridLength::Auto; rows])
        .column_spacing(SPACING)
        .row_spacing(SPACING)
        .keyed_children(children)
        .into()
}

fn zone_card(zone: &crate::viewmodels::lighting::Zone, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let index = zone.index;
    let mut header: Vec<View> = vec![
        theme::body_strong(zone.name())
            .vertical_alignment(VerticalAlignment::Center)
            .into(),
    ];
    if zone.switchable {
        header.push(theme::bare_toggle(
            zone.on,
            crate::app::sync_callback(cx, move |on: bool| Msg::Lighting(LightingMsg::ZoneOn(index, on))),
        ));
    }
    let picker = color_picker(
        zone.color,
        crate::app::sync_callback(cx, move |c: Color| Msg::Lighting(LightingMsg::ZoneColor(index, rgb(c)))),
    );
    let button = color_button(&format!("rim-zone-{index}"), zone.shown_color, zone.on, 8.0, theme)
        .height(44.0)
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .flyout_with(Flyout::rich(picker))
        .tooltip(l10n::get(
            "Lighting_ZoneColor/[using:Microsoft.UI.Xaml.Controls]ToolTipService.ToolTip",
        ));
    let body = StackPanel::new()
        .spacing(12.0)
        .children((Grid::new().children(header), button));
    theme::card(theme).content(body).into()
}

/// The effect, its speed and direction, and its colour.
fn effects(vm: &LightingViewModel, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let names: Vec<String> = vm.effects.iter().map(|e| e.name.clone()).collect();
    let current = vm.effect_index;
    let list = ComboBox::new()
        .items_source(names)
        .selected_index(Some(current))
        .min_width(220.0)
        .vertical_alignment(VerticalAlignment::Center)
        .automation_name(l10n::get(
            "Lighting_EffectList/[using:Microsoft.UI.Xaml.Automation]AutomationProperties.Name",
        ))
        .on_selection_changed(crate::app::sync_callback(cx, move |index: Option<usize>| {
            Msg::Lighting(LightingMsg::Effect(index.unwrap_or(current)))
        }));
    let description = theme::caption_muted(vm.effect_description(), theme)
        .vertical_alignment(VerticalAlignment::Center)
        .grid_column(1);
    let choice = Grid::new()
        .columns([GridLength::Auto, GridLength::STAR])
        .column_spacing(16.0)
        .children((list, description));

    let mut settings: Vec<View> = Vec::new();
    if vm.effect_uses_speed() {
        let (low, high) = (vm.speed_minimum(), vm.speed_maximum());
        let slider = Slider::new()
            .header(TextBlock::new().text(l10n::get("Lighting_Speed/Header")))
            .minimum(low)
            .maximum(high)
            .step_frequency(1.0)
            .value(vm.speed)
            .on_value_changed(crate::app::sync_callback(cx, |value: f64| {
                Msg::Lighting(LightingMsg::Speed(value))
            }));
        let intervals = (high - low).round().max(0.0) as usize;
        settings.push(slider_ticks::with_ticks(slider, intervals, theme));
    }
    if vm.effect_uses_direction() {
        let segments: Vec<Segment> = vm.directions.iter().map(Segment::text).collect();
        let directions = Segmented {
            segments: &segments,
            selected: Some(vm.direction_index),
            enabled: true,
            stretch: true,
            theme,
        }
        .view(|i| cx.message(Msg::Lighting(LightingMsg::Direction(i))));
        settings.push(
            StackPanel::new()
                .spacing(6.0)
                .grid_column(1)
                .children((TextBlock::new().text(l10n::get("Lighting_Direction/Text")), directions))
                .into(),
        );
    }
    let settings = Grid::new()
        .columns([GridLength::STAR, GridLength::STAR])
        .column_spacing(24.0)
        .children(settings);
    let mut parts: Vec<View> = vec![
        theme::card(theme)
            .content(StackPanel::new().spacing(16.0).children((choice, settings)))
            .into(),
    ];

    if vm.effect_uses_color() {
        let mut header: Vec<View> = vec![
            theme::body_strong(l10n::get("Lighting_EffectColor/Text"))
                .vertical_alignment(VerticalAlignment::Center)
                .into(),
        ];
        if vm.effect_takes_random_color() {
            header.push(
                CheckBox::new()
                    .content(TextBlock::new().text(l10n::get("Lighting_RandomColor/Content")))
                    .is_checked(Some(vm.random_color))
                    .min_width(0.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .on_is_checked_changed(crate::app::sync_callback(cx, |on: Option<bool>| {
                        Msg::Lighting(LightingMsg::RandomColor(on.unwrap_or(false)))
                    }))
                    .into(),
            );
        }
        let mut card: Vec<View> = vec![Grid::new().children(header).into()];
        if vm.effect_color_chosen() {
            let mut colors = vec![swatches(SwatchTarget::Effect, theme, cx)];
            colors.push(any_color(
                vm.effect_color,
                crate::app::sync_callback(cx, |c: Color| Msg::Lighting(LightingMsg::EffectColor(rgb(c)))),
            ));
            card.push(
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(10.0)
                    .children(colors)
                    .into(),
            );
        }
        parts.push(
            theme::card(theme)
                .content(StackPanel::new().spacing(10.0).children(card))
                .into(),
        );
    }
    StackPanel::new().spacing(16.0).children(parts).into()
}

/// The quick colour picks, in a row of their own (as the C# app's ItemsRepeater, so the buttons after it round to the
/// same pixels).
fn swatches(target: SwatchTarget, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let buttons: Vec<View> = SWATCHES
        .iter()
        .enumerate()
        .map(|(i, &color)| {
            let (msg, key) = match target {
                SwatchTarget::AllZones => (LightingMsg::SetAllZones(color), format!("rim-all-{i}")),
                SwatchTarget::Effect => (LightingMsg::EffectColor(color), format!("rim-effect-{i}")),
                SwatchTarget::Keys => (LightingMsg::PaintKeys(color), format!("rim-keys-{i}")),
            };
            color_button(&key, color, true, 15.0, theme)
                .width(30.0)
                .height(30.0)
                .on_click(cx.message(Msg::Lighting(msg)))
                .into()
        })
        .collect();
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(10.0)
        .children(buttons)
        .into()
}

/// The "any colour" button: a colour picker in a flyout.
fn any_color(color: RgbColor, on_change: Callback<Color>) -> View {
    Button::new()
        .content(FontIcon::new().glyph("\u{E710}").font_size(12.0))
        .width(30.0)
        .height(30.0)
        .padding(Thickness::uniform(0.0))
        .resource_overrides(ResourceOverrides::new().set("ControlCornerRadius", CornerRadius::uniform(15.0)))
        .flyout_with(Flyout::rich(color_picker(color, on_change)))
        .tooltip(l10n::get(
            "Lighting_AnyColor/[using:Microsoft.UI.Xaml.Controls]ToolTipService.ToolTip",
        ))
}

fn color_picker(color: RgbColor, on_change: Callback<Color>) -> ColorPicker {
    // The ring and the hidden "more" button come from the app-wide ColorPicker style.
    ColorPicker::new()
        .color(Color::rgb(color.r, color.g, color.b))
        .is_alpha_enabled(false)
        .is_color_channel_text_input_visible(true)
        .is_hex_input_visible(true)
        .on_color_changed(on_change)
}

/// A button filled with `color` (C#'s ColorButtonStyle): a shade lighter under the pointer, lighter still pressed, the
/// accent's disabled fill when off; its rim drawn as WinUI's accent controls' (a darker foot). `key` names the rim's
/// canvas, unique on the page.
fn color_button(key: &str, color: RgbColor, enabled: bool, radius: f64, theme: Theme) -> Button {
    let fill = Color::rgb(color.r, color.g, color.b);
    let shade = |alpha: f64| Color::argb((255.0 * alpha).round() as u8, color.r, color.g, color.b);
    let rim = CanvasInput::new(
        ColorRim {
            radius: radius as f32,
            enabled,
        },
        theme.palette(),
    );
    Button::new()
        .background(fill)
        .padding(Thickness::uniform(0.0))
        .horizontal_content_alignment(HorizontalAlignment::Stretch)
        .vertical_content_alignment(VerticalAlignment::Stretch)
        .is_enabled(enabled)
        .resource_overrides(
            ResourceOverrides::new()
                .set("ControlCornerRadius", CornerRadius::uniform(radius))
                .set("ButtonBorderThemeThickness", Thickness::uniform(0.0))
                .set("ButtonBackgroundPointerOver", shade(0.9))
                .set("ButtonBackgroundPressed", shade(0.8))
                .set("ButtonBackgroundDisabled", theme.accent_disabled()),
        )
        .content(component::<Canvas<ColorRim>>(key, rim))
}

fn rgb(color: Color) -> RgbColor {
    RgbColor::new(color.r, color.g, color.b)
}

/// The page is on screen and shows a zoned keyboard, whose preview tells the zones' buttons when to change.
pub fn preview_shows_zones(model: &Model) -> bool {
    model.shell.page == Page::Lighting && model.window_visible && model.lighting.is_keyboard()
}
