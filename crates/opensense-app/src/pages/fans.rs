//! The Fans page: the fan mode, each fan, Auto's boost, CoolBoost, the fan table, Dust Defender, Custom's per-fan
//! boosts and curves, and handing the fans back when OpenSense stops.

use windows_reactor::*;

use crate::app::{FansMsg, Model, Msg};
use crate::controls::fan_curve_editor::{CurveEditorInput, FanCurveEditor};
use crate::controls::fan_rotor::{FanRotor, FanRotorInput};
use crate::controls::segmented::{Segment, Segmented};
use crate::controls::settings_card::SettingsCard;
use crate::controls::slider_ticks;
use crate::controls::tile_grid;
use crate::format;
use crate::localization::{self as l10n, names};
use crate::shell::window::MainWindow;
use crate::theme::{self, Theme};
use crate::viewmodels::fans::{FAN_MODES, ManualFan};
use crate::viewmodels::monitor::FanReading;

const MIN_COLUMN_WIDTH: f64 = 260.0;

pub fn view(model: &Model, theme: Theme, animate_boost: bool, cx: &mut ViewContext<MainWindow>) -> Vec<View> {
    let fans = &model.fans;
    let width = model.page_width();
    let mut children: Vec<View> = vec![
        theme::page_title(l10n::get("Fans_Title/Text")).into(),
        mode_card(model, theme, cx),
    ];

    let tiles: Vec<(String, View)> = model
        .monitor
        .fans
        .iter()
        .map(|fan| {
            (
                format!("fan-{}", fan.id.name()),
                fan_tile(fan, model, theme, animate_boost),
            )
        })
        .collect();
    if !tiles.is_empty() {
        children.push(tile_grid::view(tiles, width, MIN_COLUMN_WIDTH));
    }

    if let Some(reason) = &fans.lock_reason {
        children.push(
            InfoBar::new()
                .message(reason)
                .severity(InfoBarSeverity::Informational)
                .is_closable(false)
                .is_open(true)
                .into(),
        );
    }

    // Auto: the firmware, boosted along a fixed curve when it gets hot (full speed where Custom speeds are the fans' own).
    if fans.is_auto() {
        let switch = theme::toggle(fans.auto_boost_enabled).on_toggled(crate::app::sync_callback(cx, |on: bool| {
            Msg::Fans(FansMsg::AutoBoost(on))
        }));
        children.push(
            SettingsCard::new("\u{EA18}", l10n::get("Fans_AutoBoost/Header"))
                .description(fans.auto_boost_description())
                .content(switch)
                .view(theme, width),
        );
    }
    // CoolBoost raises the firmware's own speed: Auto uses it, Custom adds to it (unless Custom speeds are the fans' own).
    if fans.show_cool_boost() {
        let switch = theme::toggle(fans.cool_boost).on_toggled(crate::app::sync_callback(cx, |on: bool| {
            Msg::Fans(FansMsg::CoolBoost(on))
        }));
        children.push(
            SettingsCard::new("\u{E9CA}", "CoolBoost")
                .description(fans.cool_boost_description())
                .content(switch)
                .view(theme, width),
        );
    }
    // The embedded controller's own fan curve (Acer's software picks it with the GPU overclock level).
    if fans.show_fan_table() {
        let names: Vec<String> = [
            "Fans_FanTableStandard/Content",
            "Fans_FanTableFaster/Content",
            "Fans_FanTableFastest/Content",
        ]
        .iter()
        .map(|key| l10n::get(key).to_owned())
        .collect();
        let current = fans.fan_table_index;
        let combo = ComboBox::new()
            .items_source(names)
            .selected_index(Some(current))
            .min_width(160.0)
            .on_selection_changed(crate::app::sync_callback(cx, move |index: Option<usize>| {
                Msg::Fans(FansMsg::FanTable(index.unwrap_or(current)))
            }));
        children.push(
            SettingsCard::new("\u{E9D9}", l10n::get("Fans_FanTable/Header"))
                .description(l10n::get("Fans_FanTable/Description"))
                .content(combo)
                .view(theme, width),
        );
    }
    // Dust Defender: the firmware runs the fans backwards for a moment; fan control waits meanwhile.
    if fans.dust_defender_available {
        let mut controls: Vec<View> = Vec::new();
        if fans.dust_defender_running {
            controls.push(ProgressRing::new().is_active(true).width(20.0).height(20.0).into());
        }
        controls.push(
            Button::new()
                .content(TextBlock::new().text(l10n::get("Fans_CleanNow/Content")))
                .on_click(cx.message(Msg::Fans(FansMsg::CleanFans)))
                .into(),
        );
        children.push(
            SettingsCard::new("\u{EA99}", "DustDefender")
                .description(fans.dust_defender_status())
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(12.0)
                        .children(controls),
                )
                .view(theme, width),
        );
    }

    // Custom: per fan, a fixed boost or a curve.
    if fans.is_custom() && !fans.manual_fans.is_empty() {
        let fahrenheit = model.monitor.use_fahrenheit;
        let cards: Vec<View> = fans
            .manual_fans
            .iter()
            .enumerate()
            .map(|(i, fan)| manual_card(i, fan, fahrenheit, theme, cx))
            .collect();
        children.push(StackPanel::new().spacing(16.0).children(cards).into());
    }

    children.push(theme::section_header(l10n::get("Fans_Safety/Text")).into());
    let switch = theme::toggle(fans.restore_auto_on_exit).on_toggled(crate::app::sync_callback(cx, |on: bool| {
        Msg::Fans(FansMsg::RestoreAutoOnExit(on))
    }));
    children.push(
        SettingsCard::new("\u{E7E8}", l10n::get("Fans_HandBack/Header"))
            .description(l10n::get("Fans_HandBack/Description"))
            .content(switch)
            .view(theme, width),
    );
    children
}

fn mode_card(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let fans = &model.fans;
    let segments: Vec<Segment> = FAN_MODES
        .iter()
        .map(|mode| Segment::text(names::fan_mode(*mode)))
        .collect();
    let modes = Segmented {
        segments: &segments,
        selected: Some(fans.mode_index()),
        enabled: fans.has_fans,
        stretch: true,
        theme,
    }
    .view(|i| cx.message(Msg::Fans(FansMsg::Mode(FAN_MODES[i]))));
    theme::card(theme)
        .content(
            StackPanel::new()
                .spacing(10.0)
                .children((modes, theme::caption_muted(fans.mode_description(), theme))),
        )
        .into()
}

/// A fan: its name and what drives it, its rotor, its speed.
fn fan_tile(fan: &FanReading, model: &Model, theme: Theme, animate_boost: bool) -> View {
    let rotor = FanRotorInput {
        rpm: fan.rpm.unwrap_or(0),
        boost: fan.boost.map(f64::from),
        palette: theme.palette(),
        animate: model.animate(),
        animate_boost,
    };
    // The unit's text sits lower by the difference between the number and unit baselines (measured).
    let speed = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .horizontal_alignment(HorizontalAlignment::Center)
        .children((
            TextBlock::new()
                .text(format::rpm_number(fan.rpm))
                .font_size(32.0)
                .font_weight(FontWeight::SEMI_BOLD)
                .font_family("Segoe UI Variable Display"),
            TextBlock::new()
                .text(format!(" {}", format::rpm_suffix()))
                .foreground(theme.text_secondary())
                .line_height(40.0)
                .vertical_alignment(VerticalAlignment::Top)
                .margin(Thickness::new(0.0, 14.0, 0.0, -14.0)),
        ));
    let body = StackPanel::new().spacing(12.0).children((
        StackPanel::new().children((
            theme::body_strong(&fan.name),
            theme::caption_muted(&fan.behavior_text, theme),
        )),
        Border::new()
            .height(200.0)
            .content(component::<FanRotor>(format!("fans-rotor-{}", fan.id.name()), rotor)),
        speed,
    ));
    theme::card(theme).content(body).into()
}

/// One fan in Custom: a fixed boost or a curve.
fn manual_card(
    index: usize,
    fan: &ManualFan,
    fahrenheit: bool,
    theme: Theme,
    cx: &mut ViewContext<MainWindow>,
) -> View {
    let kinds = [
        Segment::text(l10n::get("Fans_BoostFixed/Content")),
        Segment::text(l10n::get("Fans_BoostCurve/Content")),
    ];
    let kind = Segmented {
        segments: &kinds,
        selected: Some(usize::from(fan.use_curve)),
        enabled: true,
        stretch: false,
        theme,
    }
    .view(|i| cx.message(Msg::Fans(FansMsg::Kind(index, i == 1))));
    let mut header: Vec<View> = vec![
        theme::subtitle(&fan.name)
            .vertical_alignment(VerticalAlignment::Center)
            .into(),
    ];
    if fan.use_curve {
        let presets = DropDownButton::new()
            .content(TextBlock::new().text(l10n::get("Fans_Presets/Content")))
            .grid_column(1)
            .menu(Menu::new(
                [MenuItem::item("default", l10n::get("Fans_PresetDefault/Text"))],
                cx.callback(move |_: Key| Msg::Fans(FansMsg::DefaultCurve(index))),
            ));
        header.push(presets);
    }
    header.push(Border::new().grid_column(2).content(kind).into());
    let header = Grid::new()
        .columns([GridLength::STAR, GridLength::Auto, GridLength::Auto])
        .column_spacing(8.0)
        .children(header);

    let body: View = if fan.use_curve {
        let editor = CurveEditorInput {
            curve: fan.curve.curve.clone(),
            live_temperature: fan.curve.live_temperature,
            live_percent: fan.curve.live_percent,
            fahrenheit,
            palette: theme.palette(),
            on_change: cx.callback(move |curve| Msg::Fans(FansMsg::Curve(index, curve))),
        };
        StackPanel::new()
            .spacing(12.0)
            .children((
                Border::new()
                    .height(300.0)
                    .content(component::<FanCurveEditor>(format!("curve-{}", fan.id.name()), editor)),
                theme::caption_muted(l10n::get("Fans_CurveHelp/Text"), theme),
            ))
            .into()
    } else {
        let slider = Slider::new()
            .header(TextBlock::new().text(&fan.percent_header))
            .minimum(0.0)
            .maximum(100.0)
            .step_frequency(10.0)
            .value(fan.percent)
            .on_value_changed(crate::app::sync_callback(cx, move |value: f64| {
                Msg::Fans(FansMsg::Percent(index, value))
            }));
        let slider = slider_ticks::with_ticks(boost_keys(index, fan.percent, slider, cx), 10, theme);
        StackPanel::new()
            .spacing(12.0)
            .children((theme::big_number(fan.percent_text()), slider))
            .into()
    };
    theme::card(theme)
        .content(StackPanel::new().spacing(12.0).children((header, body)))
        .into()
}

/// The arrow keys move the fixed boost a whole step (WinUI's default SmallChange of 1 rounds back to the step it left);
/// Home and End go to the ends.
fn boost_keys(index: usize, percent: f64, slider: Slider, cx: &mut ViewContext<MainWindow>) -> View {
    let sender = cx.sender();
    let step = f64::from(opensense_contract::control::fan_speed::STEP);
    let keys = RoutedCallback::new(move |info: KeyEventInfo| {
        let right_to_left = l10n::is_right_to_left();
        let value = match info.key {
            VirtualKey::UP => percent + step,
            VirtualKey::DOWN => percent - step,
            VirtualKey::RIGHT => {
                if right_to_left {
                    percent - step
                } else {
                    percent + step
                }
            }
            VirtualKey::LEFT => {
                if right_to_left {
                    percent + step
                } else {
                    percent - step
                }
            }
            VirtualKey::HOME => 0.0,
            VirtualKey::END => 100.0,
            _ => return false,
        };
        // False only once the window has closed, when nothing is left to update.
        let _ = sender.send(Msg::Fans(FansMsg::Percent(index, value.clamp(0.0, 100.0))));
        true
    });
    Border::new().on_preview_key_down(keys).content(slider).into()
}
