//! The dashboard: temperature and fan tiles, then the cooling and performance cards.

use windows_reactor::*;

use crate::app::{FansMsg, Model, Msg, SystemMsg};
use crate::controls::canvas::{Canvas, CanvasInput};
use crate::controls::fan_rotor::{FanRotor, FanRotorInput};
use crate::controls::history_chart::HistoryChart;
use crate::controls::segmented::{Segment, Segmented};
use crate::controls::tile_grid;
use crate::format::{self, SharedHistory, temperature_scale};
use crate::localization::{self as l10n, names};
use crate::shell::window::MainWindow;
use crate::theme::{self, Theme};
use crate::viewmodels::fans::FAN_MODES;
use crate::viewmodels::monitor::FanReading;

/// The temperature dot's colour while there is no reading.
const UNKNOWN_TEMPERATURE: Color = Color::argb(0x66, 0x80, 0x80, 0x80);
const MIN_COLUMN_WIDTH: f64 = 240.0;

pub fn view(model: &Model, theme: Theme, animate_boost: bool, cx: &mut ViewContext<MainWindow>) -> Vec<View> {
    let mut children: Vec<View> = vec![theme::page_title(l10n::get("Dashboard_Title/Text")).into()];
    if model.fans.failsafe {
        children.push(
            InfoBar::new()
                .title(l10n::get("Dashboard_Failsafe/Title"))
                .message(l10n::get("Dashboard_Failsafe/Message"))
                .severity(InfoBarSeverity::Warning)
                .is_closable(false)
                .is_open(true)
                .into(),
        );
    }
    children.push(tiles(model, theme, animate_boost));
    children.push(controls(model, theme, cx));
    children
}

/// Temperatures and fans.
fn tiles(model: &Model, theme: Theme, animate_boost: bool) -> View {
    let monitor = &model.monitor;
    let mut tiles = vec![(
        "cpu".to_owned(),
        temperature_tile(
            "cpu-chart",
            l10n::get("Dashboard_CpuTemperature/Text"),
            monitor.cpu_temperature(),
            monitor.cpu_temperature_text(),
            l10n::format("Dashboard_LoadDetail", &[&monitor.cpu_load_text(), &monitor.cpu_name]),
            &monitor.cpu_history,
            &monitor.cpu_load_history,
            theme,
        ),
    )];
    if monitor.has_gpu {
        let detail = if monitor.gpu_asleep() {
            l10n::format("Dashboard_AsleepDetail", &[&monitor.gpu_name])
        } else {
            l10n::format("Dashboard_LoadDetail", &[&monitor.gpu_load_text(), &monitor.gpu_name])
        };
        tiles.push((
            "gpu".to_owned(),
            temperature_tile(
                "gpu-chart",
                l10n::get("Dashboard_GpuTemperature/Text"),
                monitor.gpu_temperature(),
                monitor.gpu_temperature_text(),
                detail,
                &monitor.gpu_history,
                &monitor.gpu_load_history,
                theme,
            ),
        ));
    }
    for fan in &monitor.fans {
        tiles.push((
            format!("fan-{}", fan.id.name()),
            fan_tile(fan, model, theme, animate_boost),
        ));
    }
    tile_grid::view(tiles, model.page_width(), MIN_COLUMN_WIDTH)
}

/// `key`: the chart's, unique on the page (component keys are the page's, not the tile's).
#[expect(
    clippy::too_many_arguments,
    reason = "the CPU and GPU tiles differ in every one of them"
)]
fn temperature_tile(
    key: &'static str,
    caption: &str,
    celsius: Option<f64>,
    value: String,
    detail: String,
    history: &SharedHistory,
    load: &SharedHistory,
    theme: Theme,
) -> View {
    let dot = Border::new()
        .width(8.0)
        .height(8.0)
        .corner_radius(CornerRadius::uniform(4.0))
        .horizontal_alignment(HorizontalAlignment::Right)
        .vertical_alignment(VerticalAlignment::Center)
        .background(celsius.map_or(UNKNOWN_TEMPERATURE, |celsius| {
            temperature_scale::color_for(celsius).into()
        }));
    let header = Grid::new()
        .margin(Thickness::new(0.0, 0.0, 0.0, 4.0))
        .children((theme::caption_muted(caption, theme), dot));
    let chart = CanvasInput::new(
        HistoryChart {
            series: history.snapshot(),
            secondary: Some(load.snapshot()),
        },
        theme.palette(),
    );
    let body = Grid::new()
        .rows([GridLength::Auto, GridLength::Auto, GridLength::Auto, GridLength::STAR])
        .row_spacing(2.0)
        .children((
            header,
            theme::tile_value(value).grid_row(1),
            theme::caption_muted(detail, theme)
                .text_wrapping(TextWrapping::NoWrap)
                .text_trimming(TextTrimming::CharacterEllipsis)
                .grid_row(2),
            Border::new()
                .grid_row(3)
                .min_height(110.0)
                .margin(Thickness::new(0.0, 12.0, 0.0, 0.0))
                .content(component::<Canvas<HistoryChart>>(key, chart)),
        ));
    theme::card(theme)
        .padding(Thickness::uniform(16.0))
        .content(body)
        .into()
}

/// A fan: its speed and what drives it, and a rotor that shrinks to fit when the tile is narrow.
fn fan_tile(fan: &FanReading, model: &Model, theme: Theme, animate_boost: bool) -> View {
    // Both lines are 40 px high with the text at their top, and the unit's baseline sits 14 px above the number's
    // (measured): move it down so number and unit share a baseline.
    let speed = StackPanel::new().orientation(Orientation::Horizontal).children((
        theme::tile_value(format::rpm_number(fan.rpm)),
        TextBlock::new()
            .text(format!(" {}", format::rpm_suffix()))
            .foreground(theme.text_secondary())
            .line_height(40.0)
            .vertical_alignment(VerticalAlignment::Top)
            .margin(Thickness::new(0.0, 14.0, 0.0, -14.0)),
    ));
    let text = StackPanel::new()
        .vertical_alignment(VerticalAlignment::Center)
        .children((
            speed,
            theme::caption_muted(&fan.behavior_text, theme)
                .text_wrapping(TextWrapping::NoWrap)
                .text_trimming(TextTrimming::CharacterEllipsis),
        ));
    let rotor = FanRotorInput {
        rpm: fan.rpm.unwrap_or(0),
        boost: fan.boost.map(f64::from),
        palette: theme.palette(),
        animate: model.animate(),
        animate_boost,
    };
    let row = Grid::new()
        .grid_row(1)
        .columns([GridLength::Auto, GridLength::STAR])
        .column_spacing(12.0)
        .children((
            text,
            Border::new()
                .grid_column(1)
                .height(150.0)
                .vertical_alignment(VerticalAlignment::Center)
                .content(component::<FanRotor>(format!("rotor-{}", fan.id.name()), rotor)),
        ));
    let body = Grid::new()
        .rows([GridLength::Auto, GridLength::STAR])
        .row_spacing(4.0)
        .children((theme::caption_muted(&fan.name, theme), row));
    theme::card(theme)
        .padding(Thickness::uniform(16.0))
        .content(body)
        .into()
}

/// The cooling and performance cards (Performance alone, across the page, where nothing drives the fans).
fn controls(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let fans = &model.fans;
    let mut cards: Vec<View> = Vec::new();
    if fans.cooling_available {
        cards.push(cooling_card(model, theme, cx));
    }
    let performance = performance_card(model, theme, cx);
    cards.push(if fans.cooling_available {
        Border::new().grid_column(1).content(performance).into()
    } else {
        Border::new().grid_column_span(2).content(performance).into()
    });
    Grid::new()
        .columns([GridLength::STAR, GridLength::STAR])
        .column_spacing(16.0)
        .children(cards)
        .into()
}

fn cooling_card(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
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
    let mut children: Vec<View> = vec![
        theme::subtitle(l10n::get("Dashboard_Cooling/Text")).into(),
        modes,
        theme::caption_muted(fans.mode_description(), theme).into(),
    ];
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
    if fans.cool_boost_available {
        let text = StackPanel::new().children((
            theme::body_strong("CoolBoost"),
            theme::caption_muted(l10n::get("Dashboard_CoolBoost/Text"), theme),
        ));
        let switch = theme::bare_toggle(
            fans.cool_boost,
            crate::app::sync_callback(cx, |on: bool| Msg::Fans(FansMsg::CoolBoost(on))),
        );
        children.push(Grid::new().children((text, switch)).into());
    }
    theme::card(theme)
        .content(StackPanel::new().spacing(12.0).children(children))
        .into()
}

fn performance_card(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let fans = &model.fans;
    let system = &model.system;
    let mut children: Vec<View> = vec![theme::subtitle(l10n::get("Dashboard_Performance/Text")).into()];
    if fans.operating_modes_available {
        let segments: Vec<Segment> = fans
            .operating_modes
            .iter()
            .map(|option| Segment::text(&option.name))
            .collect();
        let modes = Segmented {
            segments: &segments,
            selected: fans.operating_mode_index,
            enabled: true,
            stretch: true,
            theme,
        }
        .view(|i| cx.message(Msg::Fans(FansMsg::OperatingMode(i))));
        let mut section: Vec<View> = vec![
            modes,
            theme::caption_muted(fans.operating_mode_description(), theme).into(),
        ];
        if let Some(note) = &fans.operating_mode_note {
            section.push(theme::caption(note).foreground(theme.caution()).into());
        }
        children.push(StackPanel::new().spacing(12.0).children(section).into());
    }
    if system.power_plans_available {
        let names: Vec<String> = system.power_plans.iter().map(|plan| plan.name.clone()).collect();
        let combo = ComboBox::new()
            .header(TextBlock::new().text(l10n::get("Dashboard_PowerPlan/Header")))
            .items_source(names)
            .selected_index(system.selected_power_plan)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .on_selection_changed(crate::app::sync_callback(cx, |index: Option<usize>| {
                Msg::System(SystemMsg::PowerPlan(index))
            }));
        children.push(StackPanel::new().spacing(8.0).children((combo,)).into());
    }
    let power_source = l10n::get(if model.monitor.on_ac_power() {
        "PowerSource_PluggedIn"
    } else {
        "PowerSource_Battery"
    });
    let mut facts: Vec<View> = vec![
        StackPanel::new()
            .children((
                theme::caption_muted(l10n::get("Dashboard_PowerSource/Text"), theme),
                theme::body_strong(power_source),
            ))
            .into(),
    ];
    if model.monitor.has_system_temperature {
        facts.push(
            StackPanel::new()
                .grid_column(1)
                .children((
                    theme::caption_muted(l10n::get("Dashboard_SystemTemperature/Text"), theme),
                    theme::body_strong(model.monitor.system_temperature_text()),
                ))
                .into(),
        );
    }
    children.push(
        Grid::new()
            .columns([GridLength::Auto, GridLength::Auto])
            .column_spacing(24.0)
            .children(facts)
            .into(),
    );
    theme::card(theme)
        .content(StackPanel::new().spacing(12.0).children(children))
        .into()
}
