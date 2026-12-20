//! Lighting page: device selector, hero keyboard/light-bar preview with segmented brightness bar,
//! Static/Effect/Per-key mode switch, 2×2 glowing zone cards grid, circular quick-color palette,
//! Effect controls (`PreferencesGroup`), interactive per-key editor, and Keyboard settings group.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::{FRAC_PI_2, PI};
use std::rc::Rc;

use gtk4::cairo;
use gtk4::gdk;
use gtk4::gio;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use opensense_contract::hardware::RgbColor;
use opensense_contract::lighting::{
    KeyboardLayout, LightingDeviceInfo, LightingDirection, LightingEffect, LightingLocation, LightingSettings,
};

use crate::format::{self, Rgba, temperature_scale::lerp};
use crate::localization::{self as l10n, names};
use crate::pages::{Action, ActionFn, KeyGroup, LightModeTab, clear_box};
use crate::session::Session;
use crate::widgets::per_key_keyboard::{LightingCanvas, LightingPreviewState, PreviewKind};

pub const SWATCHES: [RgbColor; 10] = [
    RgbColor::new(0xFF, 0x3B, 0x30),
    RgbColor::new(0xFF, 0x95, 0x00),
    RgbColor::new(0xFF, 0xD6, 0x0A),
    RgbColor::new(0x34, 0xC7, 0x59),
    RgbColor::new(0x00, 0xC7, 0xBE),
    RgbColor::new(0x0A, 0x84, 0xFF),
    RgbColor::new(0x5E, 0x5C, 0xE6),
    RgbColor::new(0xBF, 0x5A, 0xF2),
    RgbColor::new(0xFF, 0x2D, 0x55),
    RgbColor::new(0xFF, 0xFF, 0xFF),
];

const LAYOUTS: [KeyboardLayout; 3] = [KeyboardLayout::Ansi, KeyboardLayout::Iso, KeyboardLayout::Jis];

pub struct LightingPage {
    scroll: gtk4::ScrolledWindow,
    content: gtk4::Box,
    on_action: ActionFn,
}

impl LightingPage {
    pub fn new(on_action: ActionFn) -> Self {
        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(12)
            .build();
        content.add_css_class("page-scroll-content");

        let clamp = adw::Clamp::builder()
            .maximum_size(980)
            .tightening_threshold(700)
            .child(&content)
            .build();

        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vexpand(true)
            .hexpand(true)
            .child(&clamp)
            .build();

        Self {
            scroll,
            content,
            on_action,
        }
    }

    pub fn widget(&self) -> &gtk4::ScrolledWindow {
        &self.scroll
    }

    pub fn rebuild(
        &self,
        session: &Session,
        active_device_id: Option<&str>,
        draft: Option<&LightingSettings>,
        selected_keys: &BTreeSet<String>,
    ) {
        clear_box(&self.content);
        let caps = session.capabilities();
        let lights = &caps.lights;
        if lights.is_empty() {
            let empty = adw::StatusPage::builder()
                .icon_name("preferences-color-symbolic")
                .title(l10n::get("Lighting_Title/Text"))
                .build();
            self.content.append(&empty);
            return;
        }

        let device = active_device_id
            .and_then(|id| lights.iter().find(|d| d.id == id))
            .unwrap_or(&lights[0]);

        let current = draft
            .cloned()
            .or_else(|| session.settings().lighting.get(&device.id).cloned())
            .or_else(|| session.initial_lighting().and_then(|m| m.get(&device.id).cloned()))
            .unwrap_or_else(|| LightingSettings::for_device(device));

        // Device selector pill switcher when multiple lights exist.
        if lights.len() > 1 {
            let bar = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .halign(gtk4::Align::Center)
                .build();
            bar.add_css_class("linked");

            let mut head: Option<gtk4::ToggleButton> = None;
            for light in lights {
                let label = device_label(light, lights);
                let btn = segmented_icon_toggle(
                    device_icon_name(light.location),
                    &label,
                    light.id == device.id,
                );
                if let Some(ref h) = head {
                    btn.set_group(Some(h));
                } else {
                    head = Some(btn.clone());
                }
                let act = Rc::clone(&self.on_action);
                let id = light.id.clone();
                btn.connect_toggled(move |b| {
                    if b.is_active() {
                        act(Action::SelectLight(id.clone()));
                    }
                });
                bar.append(&btn);
            }
            self.content.append(&bar);
        }

        let effects: Vec<_> = device
            .effects
            .iter()
            .filter(|e| e.effect != LightingEffect::PerKey)
            .collect();
        let has_effects = !effects.is_empty();
        let has_per_key = device.offers(LightingEffect::PerKey) && !device.keys.is_empty();
        let has_keys = !device.keys.is_empty();

        let active_tab = match current.effect {
            LightingEffect::PerKey if has_per_key => LightModeTab::PerKey,
            LightingEffect::Static => LightModeTab::Static,
            _ if has_effects => LightModeTab::Effect,
            _ => LightModeTab::Static,
        };

        let active_traits = effects
            .iter()
            .copied()
            .find(|e| e.effect == current.effect)
            .or_else(|| effects.first().copied());

        // Hero Preview Card: full-width canvas + segmented brightness bar.
        let preview_card = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(12)
            .build();
        preview_card.add_css_class("card");
        preview_card.add_css_class("section-card");

        let preview_kind = if has_keys {
            PreviewKind::PerKeyKeyboard
        } else if device.location == LightingLocation::Keyboard {
            PreviewKind::ZonedKeyboard
        } else if is_light_bar_location(device.location) {
            PreviewKind::LightBar
        } else {
            PreviewKind::Logo
        };

        let mut key_colors = BTreeMap::new();
        for (k, hex) in &current.key_colors {
            key_colors.insert(k.clone(), RgbColor::from_hex(Some(hex)));
        }

        let preview_state = LightingPreviewState {
            is_per_key: active_tab == LightModeTab::PerKey,
            is_static: active_tab == LightModeTab::Static,
            effect: current.effect,
            effect_uses_color: active_traits.is_some_and(|t| t.color),
            effect_color_chosen: active_traits.is_some_and(|t| !(current.random_color && t.random_color)),
            effect_color: RgbColor::from_hex(Some(&current.effect_color)),
            brightness: f64::from(current.brightness).clamp(0.0, 100.0) / 100.0,
            zones: (0..device.zones.max(1) as usize)
                .map(|i| {
                    let z = current.zone(i);
                    (z.on || !device.zone_switches, RgbColor::from_hex(Some(&z.color)))
                })
                .collect(),
            device_keys: device.keys.clone(),
            key_colors,
            selected_keys: selected_keys.clone(),
            layout: current.layout.or(device.layout).unwrap_or(KeyboardLayout::Ansi),
            mode: preview_kind,
        };

        let act_pick = Rc::clone(&self.on_action);
        let canvas = LightingCanvas::new(move |pick| act_pick(Action::KeyPicked(pick)));
        canvas.set_state(preview_state);
        preview_card.append(canvas.widget());

        // Brightness bar row (icon | full-width segmented pills | optional Apply to all lights).
        let b_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(12)
            .valign(gtk4::Align::Center)
            .build();
        let b_icon = gtk4::Image::from_icon_name("display-brightness-symbolic");
        b_icon.add_css_class("dim-label");
        b_row.append(&b_icon);

        let levels = &device.brightness_levels;
        if !levels.is_empty() && levels.len() <= 6 {
            let linked = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .homogeneous(true)
                .hexpand(true)
                .build();
            linked.add_css_class("linked");

            let nearest = device.nearest_brightness(current.brightness);
            let mut head: Option<gtk4::ToggleButton> = None;
            for &lvl in levels {
                let text = if lvl == 0 {
                    l10n::get("Brightness_Off").to_owned()
                } else {
                    format::percent(Some(f64::from(lvl)))
                };
                let btn = gtk4::ToggleButton::builder()
                    .label(text)
                    .active(lvl == nearest)
                    .build();
                if let Some(ref h) = head {
                    btn.set_group(Some(h));
                } else {
                    head = Some(btn.clone());
                }
                let act = Rc::clone(&self.on_action);
                btn.connect_toggled(move |b| {
                    if b.is_active() {
                        act(Action::SetLightBrightness(lvl));
                    }
                });
                linked.append(&btn);
            }
            b_row.append(&linked);
        } else {
            let scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 100.0, 5.0);
            scale.set_value(f64::from(current.brightness));
            scale.set_hexpand(true);
            scale.set_draw_value(true);
            scale.set_value_pos(gtk4::PositionType::Right);
            let act = Rc::clone(&self.on_action);
            scale.connect_value_changed(move |sc| {
                act(Action::SetLightBrightness(sc.value().round() as i32));
            });
            b_row.append(&scale);
        }

        if lights.len() > 1 {
            let apply_btn = gtk4::Button::builder()
                .label(l10n::get("Lighting_ApplyToAll/Content"))
                .valign(gtk4::Align::Center)
                .build();
            apply_btn.add_css_class("pill");
            let act = Rc::clone(&self.on_action);
            apply_btn.connect_clicked(move |_| act(Action::ApplyLightingToAll));
            b_row.append(&apply_btn);
        }
        preview_card.append(&b_row);
        self.content.append(&preview_card);

        // Mode switcher (Static colours | Effect | Per-key).
        if has_effects || has_per_key {
            let mode_bar = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .homogeneous(true)
                .build();
            mode_bar.add_css_class("linked");

            let mut tabs = vec![(
                LightModeTab::Static,
                "color-select-symbolic",
                l10n::get("Lighting_Static/Content"),
            )];
            if has_effects {
                tabs.push((
                    LightModeTab::Effect,
                    "starred-symbolic",
                    l10n::get("Lighting_Effect/Content"),
                ));
            }
            if has_per_key {
                tabs.push((
                    LightModeTab::PerKey,
                    "input-keyboard-symbolic",
                    l10n::get("Lighting_PerKey/Content"),
                ));
            }

            let mut head: Option<gtk4::ToggleButton> = None;
            for (tab, icon, label) in tabs {
                let btn = segmented_icon_toggle(icon, label, tab == active_tab);
                if let Some(ref h) = head {
                    btn.set_group(Some(h));
                } else {
                    head = Some(btn.clone());
                }
                let act = Rc::clone(&self.on_action);
                btn.connect_toggled(move |b| {
                    if b.is_active() {
                        act(Action::SetLightMode(tab));
                    }
                });
                mode_bar.append(&btn);
            }
            self.content.append(&mode_bar);
        }

        // Mode-specific controls.
        match active_tab {
            LightModeTab::PerKey => self.build_per_key_card(selected_keys, &current),
            LightModeTab::Static => self.build_static_card(device, &current),
            LightModeTab::Effect => {
                if let Some(traits) = active_traits {
                    self.build_effect_card(device, &effects, traits, &current);
                }
            }
        }

        // Keyboard settings group (layout, backlight auto-off, power-on lighting).
        let show_layout = device.location == LightingLocation::Keyboard;
        let has_kb_auto_off = caps.keyboard.backlight_auto_off();
        let has_boot_anim = caps.boot_animation;
        if show_layout || has_kb_auto_off || has_boot_anim {
            let group = adw::PreferencesGroup::builder()
                .title(l10n::get("System_Keyboard/Text"))
                .build();

            if show_layout {
                let layout_names: Vec<&str> = LAYOUTS.iter().map(|&l| names::layout(l)).collect();
                let model = gtk4::StringList::new(&layout_names);
                let cur_layout = current.layout.or(device.layout).unwrap_or(KeyboardLayout::Ansi);
                let sel = LAYOUTS.iter().position(|&l| l == cur_layout).unwrap_or(0) as u32;
                let row = adw::ComboRow::builder()
                    .title(l10n::get("Lighting_Layout/Header"))
                    .model(&model)
                    .selected(sel)
                    .build();
                let act = Rc::clone(&self.on_action);
                row.connect_selected_notify(move |r| {
                    if let Some(&layout) = LAYOUTS.get(r.selected() as usize) {
                        act(Action::SetLightLayout(layout));
                    }
                });
                group.add(&row);
            }

            if has_kb_auto_off {
                let auto_off = session
                    .settings()
                    .keyboard
                    .backlight_auto_off
                    .or_else(|| session.initial_keyboard().and_then(|k| k.backlight_auto_off))
                    .unwrap_or(false);
                let row = adw::SwitchRow::builder()
                    .title(l10n::get("System_BacklightAutoOff/Header"))
                    .subtitle(l10n::get("System_BacklightAutoOff/Description"))
                    .active(auto_off)
                    .build();
                let act = Rc::clone(&self.on_action);
                row.connect_active_notify(move |r| {
                    act(Action::SetBacklightAutoOff(r.is_active()));
                });
                group.add(&row);
            }

            if has_boot_anim {
                let boot_on = session.firmware().and_then(|f| f.boot_animation).unwrap_or(false);
                let row = adw::SwitchRow::builder()
                    .title(l10n::get("System_BootAnimation/Header"))
                    .subtitle(l10n::get("System_BootAnimation/Description"))
                    .active(boot_on)
                    .build();
                let act = Rc::clone(&self.on_action);
                row.connect_active_notify(move |r| {
                    act(Action::SetBootAnimation(r.is_active()));
                });
                group.add(&row);
            }

            self.content.append(&group);
        }
    }

    fn build_per_key_card(&self, selected_keys: &BTreeSet<String>, current: &LightingSettings) {
        let card = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(14)
            .build();
        card.add_css_class("card");
        card.add_css_class("section-card");

        let hint = gtk4::Label::builder()
            .label(l10n::get("Lighting_PerKeyHint/Text"))
            .xalign(0.0)
            .wrap(true)
            .build();
        hint.add_css_class("dim-label");
        hint.add_css_class("caption");
        card.append(&hint);

        let sel_row = gtk4::FlowBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .column_spacing(8)
            .row_spacing(8)
            .max_children_per_line(8)
            .build();
        for (key, group) in [
            ("Lighting_SelectWasd/Content", KeyGroup::Wasd),
            ("Lighting_SelectArrows/Content", KeyGroup::Arrows),
            ("Lighting_SelectFunctionKeys/Content", KeyGroup::Functions),
            ("Lighting_SelectNumbers/Content", KeyGroup::Numbers),
            ("Lighting_SelectAll/Content", KeyGroup::All),
        ] {
            let btn = gtk4::Button::builder().label(l10n::get(key)).build();
            btn.add_css_class("pill");
            let act = Rc::clone(&self.on_action);
            btn.connect_clicked(move |_| act(Action::SelectKeyGroup(group)));
            sel_row.append(&btn);
        }
        let clear_btn = gtk4::Button::builder()
            .label(l10n::get("Lighting_SelectNone/Content"))
            .sensitive(!selected_keys.is_empty())
            .build();
        clear_btn.add_css_class("pill");
        {
            let act = Rc::clone(&self.on_action);
            clear_btn.connect_clicked(move |_| act(Action::ClearKeySelection));
        }
        sel_row.append(&clear_btn);
        card.append(&sel_row);

        let active_color = RgbColor::from_hex(Some(&current.effect_color));
        let color_row = palette_row(
            Some(active_color),
            active_color,
            {
                let act = Rc::clone(&self.on_action);
                move |c| act(Action::PaintKeys(c))
            },
            {
                let act = Rc::clone(&self.on_action);
                move |c| act(Action::PaintKeys(c))
            },
        );
        let off_btn = gtk4::Button::builder()
            .label(l10n::get("Lighting_TurnOffKeys/Content"))
            .valign(gtk4::Align::Center)
            .margin_start(8)
            .build();
        off_btn.add_css_class("pill");
        {
            let act = Rc::clone(&self.on_action);
            off_btn.connect_clicked(move |_| act(Action::TurnOffKeys));
        }
        color_row.append(&off_btn);
        card.append(&color_row);

        self.content.append(&card);
    }

    fn build_static_card(&self, device: &LightingDeviceInfo, current: &LightingSettings) {
        let zones_count = device.zones.max(1) as usize;
        let show_zone_grid = zones_count > 1 || device.zone_switches;

        // 2×2 Zone Cards Grid (matching Windows OpenSense banner.png).
        if show_zone_grid {
            let grid = gtk4::Grid::builder()
                .column_homogeneous(true)
                .column_spacing(14)
                .row_spacing(14)
                .build();

            for i in 0..zones_count {
                let z = current.zone(i);
                let color = RgbColor::from_hex(Some(&z.color));
                let enabled = z.on || !device.zone_switches;

                let card = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Vertical)
                    .spacing(12)
                    .build();
                card.add_css_class("card");
                card.add_css_class("section-card");
                card.add_css_class("zone-card");

                let header = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .spacing(8)
                    .valign(gtk4::Align::Center)
                    .build();
                let title = gtk4::Label::builder()
                    .label(l10n::format("Lighting_Zone", &[&(i + 1)]))
                    .xalign(0.0)
                    .hexpand(true)
                    .valign(gtk4::Align::Center)
                    .build();
                title.add_css_class("heading");
                header.append(&title);

                if device.zone_switches {
                    let sw = gtk4::Switch::builder()
                        .active(z.on)
                        .valign(gtk4::Align::Center)
                        .build();
                    let act_s = Rc::clone(&self.on_action);
                    sw.connect_state_set(move |_, active| {
                        act_s(Action::SetLightZoneOn(i, active));
                        gtk4::glib::Propagation::Proceed
                    });
                    header.append(&sw);
                } else {
                    let hex_lbl = gtk4::Label::builder()
                        .label(color.to_hex())
                        .valign(gtk4::Align::Center)
                        .build();
                    hex_lbl.add_css_class("caption");
                    hex_lbl.add_css_class("dim-label");
                    hex_lbl.add_css_class("numeric");
                    header.append(&hex_lbl);
                }
                card.append(&header);

                let act_c = Rc::clone(&self.on_action);
                let bar = zone_color_bar(color, enabled, move |c| {
                    act_c(Action::SetLightZoneColor(i, c));
                });
                card.append(&bar);

                let col = (i % 2) as i32;
                let row = (i / 2) as i32;
                let col_span = if zones_count == 3 && i == 2 { 2 } else { 1 };
                grid.attach(&card, col, row, col_span, 1);
            }
            self.content.append(&grid);
        }

        // Quick Color Palette Card ("One colour for every zone" / "Colour").
        let all_card = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(12)
            .build();
        all_card.add_css_class("card");
        all_card.add_css_class("section-card");

        let header = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .build();
        let title = gtk4::Label::builder()
            .label(if show_zone_grid {
                l10n::get("Lighting_AllZones/Text")
            } else {
                l10n::get("Lighting_Color/Text")
            })
            .xalign(0.0)
            .hexpand(true)
            .build();
        title.add_css_class("heading");
        header.append(&title);
        let first_color = RgbColor::from_hex(Some(&current.zone(0).color));
        if !show_zone_grid {
            let hex_lbl = gtk4::Label::builder()
                .label(first_color.to_hex())
                .valign(gtk4::Align::Center)
                .build();
            hex_lbl.add_css_class("caption");
            hex_lbl.add_css_class("dim-label");
            hex_lbl.add_css_class("numeric");
            header.append(&hex_lbl);
        }
        all_card.append(&header);

        if !show_zone_grid {
            let act_bar = Rc::clone(&self.on_action);
            all_card.append(&zone_color_bar(first_color, true, move |c| {
                act_bar(Action::SetLightAllZonesColor(c));
            }));
        }

        // Highlight a swatch only when all enabled zones currently match it.
        let matching_color = uniform_enabled_zone_color(device, current, zones_count);
        let row = palette_row(
            matching_color,
            first_color,
            {
                let act = Rc::clone(&self.on_action);
                move |c| act(Action::SetLightAllZonesColor(c))
            },
            {
                let act = Rc::clone(&self.on_action);
                move |c| act(Action::SetLightAllZonesColor(c))
            },
        );
        all_card.append(&row);
        self.content.append(&all_card);
    }

    fn build_effect_card(
        &self,
        device: &LightingDeviceInfo,
        effects: &[&opensense_contract::lighting::EffectTraits],
        active: &opensense_contract::lighting::EffectTraits,
        current: &LightingSettings,
    ) {
        let group = adw::PreferencesGroup::new();

        // Effect picker filtered by device's EffectTraits.
        let names_owned: Vec<String> = effects.iter().map(|t| names::effect(t.effect)).collect();
        let refs: Vec<&str> = names_owned.iter().map(String::as_str).collect();
        let model = gtk4::StringList::new(&refs);
        let sel_idx = effects.iter().position(|t| t.effect == active.effect).unwrap_or(0) as u32;
        let effect_row = adw::ComboRow::builder()
            .title(l10n::get("Lighting_Effect/Content"))
            .subtitle(names::effect_description(active, device.backend))
            .model(&model)
            .selected(sel_idx)
            .build();
        let effect_vals: Vec<LightingEffect> = effects.iter().map(|t| t.effect).collect();
        let act = Rc::clone(&self.on_action);
        effect_row.connect_selected_notify(move |r| {
            if let Some(&eff) = effect_vals.get(r.selected() as usize) {
                act(Action::SetLightEffect(eff));
            }
        });
        group.add(&effect_row);

        // Speed slider row.
        if active.speed {
            let speed_row = adw::ActionRow::builder()
                .title(l10n::get("Lighting_Speed/Header"))
                .build();
            let lo = f64::from(active.min_speed);
            let hi = f64::from(active.max_speed.max(active.min_speed + 1));
            let val = f64::from(current.speed).clamp(lo, hi);
            let scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, lo, hi, 1.0);
            scale.set_value(val);
            scale.set_width_request(220);
            scale.set_draw_value(true);
            scale.set_value_pos(gtk4::PositionType::Left);
            scale.set_valign(gtk4::Align::Center);
            let act = Rc::clone(&self.on_action);
            scale.connect_value_changed(move |sc| {
                act(Action::SetLightSpeed(sc.value().round() as i32));
            });
            speed_row.add_suffix(&scale);
            group.add(&speed_row);
        }

        // Direction segmented row.
        if active.direction() {
            let dir_row = adw::ActionRow::builder()
                .title(l10n::get("Lighting_Direction/Text"))
                .build();
            let linked = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .valign(gtk4::Align::Center)
                .build();
            linked.add_css_class("linked");
            let cur_dir: LightingDirection = if active.directions.contains(&current.direction) {
                current.direction
            } else {
                active.directions[0]
            };
            let mut head: Option<gtk4::ToggleButton> = None;
            for &dir in &active.directions {
                let btn = gtk4::ToggleButton::builder()
                    .label(names::direction(dir))
                    .active(dir == cur_dir)
                    .build();
                if let Some(ref h) = head {
                    btn.set_group(Some(h));
                } else {
                    head = Some(btn.clone());
                }
                let act = Rc::clone(&self.on_action);
                btn.connect_toggled(move |b| {
                    if b.is_active() {
                        act(Action::SetLightDirection(dir));
                    }
                });
                linked.append(&btn);
            }
            dir_row.add_suffix(&linked);
            group.add(&dir_row);
        }

        // Random colors toggle.
        if active.random_color {
            let rand_row = adw::SwitchRow::builder()
                .title(l10n::get("Lighting_RandomColor/Content"))
                .active(current.random_color)
                .build();
            let act = Rc::clone(&self.on_action);
            rand_row.connect_active_notify(move |r| {
                act(Action::SetLightRandomColor(r.is_active()));
            });
            group.add(&rand_row);
        }

        self.content.append(&group);

        // Effect color palette card.
        if active.color && !(active.random_color && current.random_color) {
            let effect_color = RgbColor::from_hex(Some(&current.effect_color));
            let color_card = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(12)
                .build();
            color_card.add_css_class("card");
            color_card.add_css_class("section-card");

            let header = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(8)
                .build();
            let lbl = gtk4::Label::builder()
                .label(l10n::get("Lighting_EffectColor/Text"))
                .xalign(0.0)
                .hexpand(true)
                .build();
            lbl.add_css_class("heading");
            header.append(&lbl);
            let hex_lbl = gtk4::Label::builder()
                .label(effect_color.to_hex())
                .valign(gtk4::Align::Center)
                .build();
            hex_lbl.add_css_class("caption");
            hex_lbl.add_css_class("dim-label");
            hex_lbl.add_css_class("numeric");
            header.append(&hex_lbl);
            color_card.append(&header);

            let row = palette_row(
                Some(effect_color),
                effect_color,
                {
                    let act = Rc::clone(&self.on_action);
                    move |c| act(Action::SetLightEffectColor(c))
                },
                {
                    let act = Rc::clone(&self.on_action);
                    move |c| act(Action::SetLightEffectColor(c))
                },
            );
            color_card.append(&row);
            self.content.append(&color_card);
        }
    }
}

fn is_light_bar_location(loc: LightingLocation) -> bool {
    matches!(
        loc,
        LightingLocation::LightBar
            | LightingLocation::InfinityMirror
            | LightingLocation::FrontLightBar
            | LightingLocation::LeftLightBar
            | LightingLocation::RightLightBar
            | LightingLocation::RearLightBar
            | LightingLocation::InfiniteRing
    )
}

fn device_icon_name(loc: LightingLocation) -> &'static str {
    if loc == LightingLocation::Keyboard {
        "input-keyboard-symbolic"
    } else if is_light_bar_location(loc) {
        "display-brightness-symbolic"
    } else {
        "starred-symbolic"
    }
}

fn segmented_icon_toggle(icon_name: &str, label: &str, active: bool) -> gtk4::ToggleButton {
    let inner = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .margin_start(6)
        .margin_end(6)
        .build();
    let icon = gtk4::Image::from_icon_name(icon_name);
    icon.set_pixel_size(16);
    let lbl = gtk4::Label::new(Some(label));
    inner.append(&icon);
    inner.append(&lbl);

    gtk4::ToggleButton::builder()
        .active(active)
        .child(&inner)
        .build()
}

fn device_label(light: &LightingDeviceInfo, all: &[LightingDeviceInfo]) -> String {
    let same: Vec<&LightingDeviceInfo> = all.iter().filter(|l| l.location == light.location).collect();
    if same.len() > 1 {
        let num = same.iter().position(|l| *l == light).map_or(1, |i| i + 1);
        l10n::format("Lighting_NumberedLight", &[&names::light(light.location), &num])
    } else {
        names::light(light.location).to_owned()
    }
}

fn uniform_enabled_zone_color(
    device: &LightingDeviceInfo,
    current: &LightingSettings,
    zones_count: usize,
) -> Option<RgbColor> {
    let mut found: Option<RgbColor> = None;
    for i in 0..zones_count {
        let z = current.zone(i);
        if device.zone_switches && !z.on {
            continue;
        }
        let c = RgbColor::from_hex(Some(&z.color));
        match found {
            None => found = Some(c),
            Some(prev) if prev == c => {}
            Some(_) => return None,
        }
    }
    found
}

/// Opens a native modal `gtk4::ColorDialog` anchored to the triggering widget's window.
fn open_color_dialog(anchor: &impl IsA<gtk4::Widget>, initial: RgbColor, on_change: Rc<dyn Fn(RgbColor)>) {
    let dialog = gtk4::ColorDialog::builder().with_alpha(false).build();
    let start = gdk::RGBA::new(
        f32::from(initial.r) / 255.0,
        f32::from(initial.g) / 255.0,
        f32::from(initial.b) / 255.0,
        1.0,
    );
    let parent = anchor.root().and_downcast::<gtk4::Window>();
    dialog.choose_rgba(parent.as_ref(), Some(&start), gio::Cancellable::NONE, move |res| {
        if let Ok(c) = res {
            let rgb = RgbColor::new(
                (c.red() * 255.0).round().clamp(0.0, 255.0) as u8,
                (c.green() * 255.0).round().clamp(0.0, 255.0) as u8,
                (c.blue() * 255.0).round().clamp(0.0, 255.0) as u8,
            );
            on_change(rgb);
        }
    });
}

/// Full-width vivid rounded color swatch bar for a Zone card (matching `banner.png`),
/// drawn cleanly in Cairo with subtle neon halo, vertical sheen, bevel rim, hover boost,
/// and keyboard/pointer activation opening a native `gtk4::ColorDialog`.
fn zone_color_bar(color: RgbColor, enabled: bool, on_change: impl Fn(RgbColor) + 'static) -> gtk4::DrawingArea {
    let tooltip = l10n::get("Lighting_ZoneColor/[using:Microsoft.UI.Xaml.Controls]ToolTipService.ToolTip");
    let area = gtk4::DrawingArea::builder()
        .content_height(42)
        .hexpand(true)
        .focusable(enabled)
        .sensitive(enabled)
        .tooltip_text(tooltip)
        .accessible_role(gtk4::AccessibleRole::Button)
        .build();
    area.update_property(&[gtk4::accessible::Property::Label(tooltip)]);

    let hovered = Rc::new(Cell::new(false));
    let pressed = Rc::new(Cell::new(false));
    let cb: Rc<dyn Fn(RgbColor)> = Rc::new(on_change);

    {
        let h = Rc::clone(&hovered);
        let p = Rc::clone(&pressed);
        area.set_draw_func(move |_w, cr, width, height| {
            let wf = f64::from(width);
            let hf = f64::from(height);
            let pad_x = 4.0;
            let pad_y = 4.0;
            let bar_w = (wf - pad_x * 2.0).max(8.0);
            let bar_h = (hf - pad_y * 2.0).max(20.0);
            let r = 8.0;
            let dark = adw::StyleManager::default().is_dark();
            let is_hover = h.get() && enabled;
            let is_press = p.get() && enabled;

            if enabled {
                let base = Rgba::rgb(color.r, color.g, color.b);
                let (br, bg, bb, _) = base.to_f64();
                let is_lit = color.r > 0 || color.g > 0 || color.b > 0;

                // Soft glowing aura around the vivid swatch bar (boosts subtly on hover).
                if is_lit {
                    let glow_scale = if is_hover { 1.45 } else { 1.0 };
                    for (ex, ey, alpha) in [(4.0, 3.5, 0.11), (2.0, 1.8, 0.20)] {
                        rounded_rect(cr, pad_x - ex, pad_y - ey, bar_w + ex * 2.0, bar_h + ey * 2.0, r + ey);
                        cr.set_source_rgba(br, bg, bb, alpha * glow_scale);
                        let _ = cr.fill();
                    }
                }

                // Vertical luminescent sheen gradient across the swatch bar.
                let lift = if is_press {
                    -0.08
                } else if is_hover {
                    0.12
                } else {
                    0.0
                };
                let mid = if lift >= 0.0 {
                    lerp(base, Rgba::rgb(255, 255, 255), lift)
                } else {
                    lerp(base, Rgba::rgb(0, 0, 0), -lift)
                };
                let top = lerp(mid, Rgba::rgb(255, 255, 255), 0.16);
                let bottom = lerp(mid, Rgba::rgb(0, 0, 0), 0.10);

                let grad = cairo::LinearGradient::new(0.0, pad_y, 0.0, pad_y + bar_h);
                let (tr, tg, tb, _) = top.to_f64();
                let (mr, mg, mb, _) = mid.to_f64();
                let (dr, dg, db, _) = bottom.to_f64();
                grad.add_color_stop_rgb(0.0, tr, tg, tb);
                grad.add_color_stop_rgb(0.5, mr, mg, mb);
                grad.add_color_stop_rgb(1.0, dr, dg, db);
                rounded_rect(cr, pad_x, pad_y, bar_w, bar_h, r);
                let _ = cr.set_source(&grad);
                let _ = cr.fill();

                // Crisp bevel rim matching WinUI's ColorRim.
                let rim = cairo::LinearGradient::new(0.0, pad_y, 0.0, pad_y + bar_h);
                rim.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, if dark { 0.28 } else { 0.32 });
                rim.add_color_stop_rgba(0.75, 1.0, 1.0, 1.0, 0.06);
                rim.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, if dark { 0.22 } else { 0.30 });
                rounded_rect(cr, pad_x + 0.5, pad_y + 0.5, bar_w - 1.0, bar_h - 1.0, r - 0.5);
                let _ = cr.set_source(&rim);
                cr.set_line_width(1.0);
                let _ = cr.stroke();
            } else {
                let off = if dark {
                    Rgba::rgb(0x2B, 0x2B, 0x33)
                } else {
                    Rgba::rgb(0xD4, 0xD4, 0xDC)
                };
                let (or, og, ob, _) = off.to_f64();
                rounded_rect(cr, pad_x, pad_y, bar_w, bar_h, r);
                cr.set_source_rgba(or, og, ob, 0.85);
                let _ = cr.fill();

                rounded_rect(cr, pad_x + 0.5, pad_y + 0.5, bar_w - 1.0, bar_h - 1.0, r - 0.5);
                cr.set_source_rgba(if dark { 1.0 } else { 0.0 }, if dark { 1.0 } else { 0.0 }, if dark { 1.0 } else { 0.0 }, 0.09);
                cr.set_line_width(1.0);
                let _ = cr.stroke();
            }
        });
    }

    if enabled {
        area.set_cursor_from_name(Some("pointer"));
        wire_interactive_canvas(&area, &hovered, &pressed, move |w| {
            open_color_dialog(w, color, Rc::clone(&cb));
        });
    }

    area
}

/// Horizontal row of generous 30px circular quick-color swatches + circular `+` custom picker button.
fn palette_row(
    selected: Option<RgbColor>,
    dialog_initial: RgbColor,
    on_pick: impl Fn(RgbColor) + 'static,
    on_custom: impl Fn(RgbColor) + 'static,
) -> gtk4::Box {
    let flow = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(4)
        .valign(gtk4::Align::Center)
        .build();

    let pick_cb: Rc<dyn Fn(RgbColor)> = Rc::new(on_pick);
    for color in SWATCHES {
        let is_sel = selected == Some(color);
        let swatch = circular_swatch(color, is_sel, Rc::clone(&pick_cb));
        flow.append(&swatch);
    }

    let custom_cb: Rc<dyn Fn(RgbColor)> = Rc::new(on_custom);
    flow.append(&custom_color_circle(dialog_initial, custom_cb));
    flow
}

fn circular_swatch(color: RgbColor, selected: bool, on_pick: Rc<dyn Fn(RgbColor)>) -> gtk4::DrawingArea {
    let area = gtk4::DrawingArea::builder()
        .content_width(38)
        .content_height(38)
        .focusable(true)
        .tooltip_text(color.to_hex())
        .valign(gtk4::Align::Center)
        .accessible_role(gtk4::AccessibleRole::Button)
        .build();
    area.update_property(&[gtk4::accessible::Property::Label(&color.to_hex())]);
    area.set_cursor_from_name(Some("pointer"));

    let hovered = Rc::new(Cell::new(false));
    let pressed = Rc::new(Cell::new(false));

    {
        let h = Rc::clone(&hovered);
        let p = Rc::clone(&pressed);
        area.set_draw_func(move |_w, cr, width, height| {
            let cx = f64::from(width) / 2.0;
            let cy = f64::from(height) / 2.0;
            let dark = adw::StyleManager::default().is_dark();
            let is_hover = h.get();
            let is_press = p.get();
            let radius = if is_press {
                13.5
            } else if is_hover {
                15.0
            } else {
                14.0
            };

            let base = Rgba::rgb(color.r, color.g, color.b);
            let (br, bg, bb, _) = base.to_f64();

            // Subtle hover glow ring or crisp active selection ring.
            if selected {
                cr.new_path();
                cr.arc(cx, cy, 17.0, 0.0, 2.0 * PI);
                if dark {
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.90);
                } else {
                    cr.set_source_rgba(0.10, 0.10, 0.14, 0.85);
                }
                cr.set_line_width(2.0);
                let _ = cr.stroke();
            } else if is_hover {
                cr.new_path();
                cr.arc(cx, cy, 17.0, 0.0, 2.0 * PI);
                cr.set_source_rgba(br, bg, bb, 0.42);
                cr.set_line_width(2.0);
                let _ = cr.stroke();
            }

            // Soft drop glow underneath hovered/selected swatch.
            if is_hover || selected {
                cr.new_path();
                cr.arc(cx, cy, radius + 2.0, 0.0, 2.0 * PI);
                cr.set_source_rgba(br, bg, bb, if is_hover { 0.24 } else { 0.18 });
                let _ = cr.fill();
            }

            // Main circular fill with subtle top highlight sheen.
            let top = lerp(base, Rgba::rgb(255, 255, 255), 0.18);
            let bot = lerp(base, Rgba::rgb(0, 0, 0), 0.10);
            let grad = cairo::LinearGradient::new(0.0, cy - radius, 0.0, cy + radius);
            let (tr, tg, tb, _) = top.to_f64();
            let (dr, dg, db, _) = bot.to_f64();
            grad.add_color_stop_rgb(0.0, tr, tg, tb);
            grad.add_color_stop_rgb(0.55, br, bg, bb);
            grad.add_color_stop_rgb(1.0, dr, dg, db);
            cr.new_path();
            cr.arc(cx, cy, radius, 0.0, 2.0 * PI);
            let _ = cr.set_source(&grad);
            let _ = cr.fill();

            // Crisp outer border ring so pure white pops in Light mode and deep tones pop in Dark mode.
            cr.new_path();
            cr.arc(cx, cy, radius - 0.5, 0.0, 2.0 * PI);
            if dark {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
            } else {
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.20);
            }
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        });
    }

    wire_interactive_canvas(&area, &hovered, &pressed, move |_| on_pick(color));
    area
}

fn custom_color_circle(initial: RgbColor, on_change: Rc<dyn Fn(RgbColor)>) -> gtk4::DrawingArea {
    let tooltip = l10n::get("Lighting_AnyColor/[using:Microsoft.UI.Xaml.Controls]ToolTipService.ToolTip");
    let area = gtk4::DrawingArea::builder()
        .content_width(38)
        .content_height(38)
        .focusable(true)
        .tooltip_text(tooltip)
        .valign(gtk4::Align::Center)
        .accessible_role(gtk4::AccessibleRole::Button)
        .build();
    area.update_property(&[gtk4::accessible::Property::Label(tooltip)]);
    area.set_cursor_from_name(Some("pointer"));

    let hovered = Rc::new(Cell::new(false));
    let pressed = Rc::new(Cell::new(false));

    {
        let h = Rc::clone(&hovered);
        let p = Rc::clone(&pressed);
        area.set_draw_func(move |_w, cr, width, height| {
            let cx = f64::from(width) / 2.0;
            let cy = f64::from(height) / 2.0;
            let dark = adw::StyleManager::default().is_dark();
            let is_hover = h.get();
            let is_press = p.get();
            let radius = if is_press {
                13.5
            } else if is_hover {
                15.0
            } else {
                14.0
            };

            let fill_alpha = if is_press {
                0.22
            } else if is_hover {
                0.16
            } else {
                0.10
            };
            let ink = if dark { 1.0 } else { 0.08 };
            cr.new_path();
            cr.arc(cx, cy, radius, 0.0, 2.0 * PI);
            cr.set_source_rgba(ink, ink, ink, fill_alpha);
            let _ = cr.fill();

            cr.new_path();
            cr.arc(cx, cy, radius - 0.5, 0.0, 2.0 * PI);
            cr.set_source_rgba(ink, ink, ink, if is_hover { 0.34 } else { 0.20 });
            cr.set_line_width(1.0);
            let _ = cr.stroke();

            // Crisp centered '+' glyph.
            let arm = 5.0;
            cr.set_source_rgba(ink, ink, ink, if is_hover { 0.96 } else { 0.80 });
            cr.set_line_width(1.8);
            cr.set_line_cap(cairo::LineCap::Round);
            cr.move_to(cx - arm, cy);
            cr.line_to(cx + arm, cy);
            cr.move_to(cx, cy - arm);
            cr.line_to(cx, cy + arm);
            let _ = cr.stroke();
        });
    }

    wire_interactive_canvas(&area, &hovered, &pressed, move |w| {
        open_color_dialog(w, initial, Rc::clone(&on_change));
    });
    area
}

fn wire_interactive_canvas(
    area: &gtk4::DrawingArea,
    hovered: &Rc<Cell<bool>>,
    pressed: &Rc<Cell<bool>>,
    on_activate: impl Fn(&gtk4::DrawingArea) + 'static,
) {
    let activate = Rc::new(on_activate);

    let motion = gtk4::EventControllerMotion::new();
    {
        let h = Rc::clone(hovered);
        let a = area.downgrade();
        motion.connect_enter(move |_, _, _| {
            h.set(true);
            if let Some(w) = a.upgrade() {
                w.queue_draw();
            }
        });
    }
    {
        let h = Rc::clone(hovered);
        let p = Rc::clone(pressed);
        let a = area.downgrade();
        motion.connect_leave(move |_| {
            h.set(false);
            p.set(false);
            if let Some(w) = a.upgrade() {
                w.queue_draw();
            }
        });
    }
    area.add_controller(motion);

    let click = gtk4::GestureClick::new();
    click.set_button(1);
    {
        let p = Rc::clone(pressed);
        let a = area.downgrade();
        click.connect_pressed(move |_, _, _, _| {
            p.set(true);
            if let Some(w) = a.upgrade() {
                w.queue_draw();
            }
        });
    }
    {
        let p = Rc::clone(pressed);
        let a = area.downgrade();
        let act = Rc::clone(&activate);
        click.connect_released(move |gesture, _, x, y| {
            let was_pressed = p.replace(false);
            if let Some(w) = a.upgrade() {
                w.queue_draw();
                let inside = x >= 0.0 && y >= 0.0 && x <= f64::from(w.width()) && y <= f64::from(w.height());
                if was_pressed && inside {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    act(&w);
                }
            }
        });
    }
    area.add_controller(click);

    let keys = gtk4::EventControllerKey::new();
    {
        let a = area.downgrade();
        let act = Rc::clone(&activate);
        keys.connect_key_pressed(move |_, key, _, _| {
            if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space) {
                if let Some(w) = a.upgrade() {
                    act(&w);
                }
                gtk4::glib::Propagation::Stop
            } else {
                gtk4::glib::Propagation::Proceed
            }
        });
    }
    area.add_controller(keys);
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    cr.new_path();
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * FRAC_PI_2);
    cr.close_path();
}
