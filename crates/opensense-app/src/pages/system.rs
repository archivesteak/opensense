//! The System page (C#'s SystemPage.xaml): keyboard and display switches, the GPU mode and clocks, the battery, what
//! shows at power-on, the Windows power plan and the BIOS's own settings, each section only where the laptop has it.

use windows_reactor::*;

use crate::app::{FansMsg, Model, Msg, SystemMsg};
use crate::controls::info_bar::{self, InfoBarAction};
use crate::controls::segmented::{Segment, Segmented};
use crate::controls::settings_card::SettingsCard;
use crate::controls::settings_expander::SettingsExpander;
use crate::localization as l10n;
use crate::notices::Severity;
use crate::shell::window::MainWindow;
use crate::theme::{self, Theme};
use crate::viewmodels::battery::BatteryViewModel;

pub fn view(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> Vec<View> {
    let width = model.page_width();
    let mut column: Vec<View> = vec![theme::page_title(l10n::get("System_Title/Text")).into()];
    keyboard(model, theme, width, cx, &mut column);
    display(model, theme, width, cx, &mut column);
    graphics(model, theme, width, cx, &mut column);
    battery(model, theme, width, cx, &mut column);
    startup(model, theme, width, cx, &mut column);
    power(model, theme, width, cx, &mut column);
    bios(model, theme, width, cx, &mut column);
    vec![StackPanel::new().spacing(4.0).children(column).into()]
}

fn header(key: &str) -> View {
    theme::section_header(l10n::get(key)).into()
}

/// A settings card with a switch (WinUI's On/Off text before it).
fn switch_card(glyph: &str, key: &str, is_on: bool, theme: Theme, width: f64, toggled: Callback<bool>) -> View {
    card(glyph, key)
        .content(theme::toggle(is_on).on_toggled(toggled))
        .view(theme, width)
}

/// A card with the header and, where there is one, the description its key has.
fn card(glyph: &str, key: &str) -> SettingsCard {
    SettingsCard::new(glyph, l10n::get(&format!("{key}/Header"))).description(l10n::get(&format!("{key}/Description")))
}

fn keyboard(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>, column: &mut Vec<View>) {
    let vm = &model.system;
    column.push(header("System_Keyboard/Text"));
    if vm.backlight_auto_off_available {
        let toggled = crate::app::sync_callback(cx, |on: bool| Msg::System(SystemMsg::BacklightAutoOff(on)));
        column.push(switch_card(
            "\u{E706}",
            "System_BacklightAutoOff",
            vm.backlight_auto_off,
            theme,
            width,
            toggled,
        ));
    }
    if vm.windows_key_available {
        let toggled = crate::app::sync_callback(cx, |on: bool| Msg::System(SystemMsg::WindowsKey(on)));
        column.push(switch_card(
            "\u{E7FC}",
            "System_WindowsKey",
            vm.windows_key,
            theme,
            width,
            toggled,
        ));
    }
    if vm.fn_lock_available {
        let toggled = crate::app::sync_callback(cx, |on: bool| Msg::System(SystemMsg::FnLock(on)));
        column.push(switch_card(
            "\u{E72E}",
            "System_FnLock",
            vm.fn_lock,
            theme,
            width,
            toggled,
        ));
    }
    // Shown once the laptop's Mode key has been pressed: nothing else tells that it has one.
    if model.fans.mode_key_available {
        let current = model.fans.mode_key_index;
        let combo = ComboBox::new()
            .items_source(vec![
                l10n::get("System_ModeKeyCycle/Content").to_owned(),
                l10n::get("System_ModeKeyTurbo/Content").to_owned(),
            ])
            .selected_index(Some(current))
            .min_width(200.0)
            .on_selection_changed(crate::app::sync_callback(cx, move |index: Option<usize>| {
                Msg::Fans(FansMsg::ModeKey(index.unwrap_or(current)))
            }));
        column.push(card("\u{E945}", "System_ModeKey").content(combo).view(theme, width));
    }
    let toggled = crate::app::sync_callback(cx, |on: bool| Msg::System(SystemMsg::StickyKeys(on)));
    column.push(switch_card(
        "\u{E765}",
        "System_StickyKeys",
        vm.sticky_keys_on,
        theme,
        width,
        toggled,
    ));
}

fn display(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>, column: &mut Vec<View>) {
    let vm = &model.system;
    if !vm.lcd_overdrive_available {
        return;
    }
    column.push(header("System_Display/Text"));
    let toggled = crate::app::sync_callback(cx, |on: bool| Msg::System(SystemMsg::LcdOverdrive(on)));
    column.push(switch_card(
        "\u{E7F4}",
        "System_LcdOverdrive",
        vm.lcd_overdrive,
        theme,
        width,
        toggled,
    ));
}

fn graphics(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>, column: &mut Vec<View>) {
    let vm = &model.system;
    let clocks = &model.gpu_clocks;
    if !vm.gpu_switch_available && !clocks.available {
        return;
    }
    column.push(header("System_Graphics/Text"));
    if vm.gpu_switch_available {
        let mut segments = vec![
            Segment::text(l10n::get("System_GpuHybrid/Content")),
            Segment::text(l10n::get("System_GpuDiscrete/Content")),
        ];
        if vm.gpu_automatic_available {
            segments.push(Segment::text(l10n::get("System_GpuAutomatic/Content")));
        }
        let switch = Segmented {
            segments: &segments,
            selected: Some(vm.gpu_mode_index),
            enabled: true,
            stretch: false,
            theme,
        }
        .view(|i| cx.message(Msg::System(SystemMsg::GpuMode(Some(i)))));
        column.push(card("\u{E7F4}", "System_GpuMode").content(switch).view(theme, width));
    }
    column.push(restart_bar(vm.restart_pending, "System_GpuRestart", theme, width, cx));
    if clocks.available {
        column.push(gpu_clocks(model, theme, width, cx));
    }
}

/// An info bar saying a restart applies the change, with a button for it. Closed, it still takes its place in the
/// column's spacing, as WinUI's closed InfoBar did on the C# page.
fn restart_bar(open: bool, key: &str, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>) -> View {
    if !open {
        return Border::new().into();
    }
    let action = InfoBarAction::new(
        l10n::get("System_RestartNow/Content"),
        cx.message(Msg::System(SystemMsg::RestartNow)),
    );
    info_bar::view(
        theme,
        Severity::Informational,
        l10n::get(&format!("{key}/Title")),
        l10n::get(&format!("{key}/Message")),
        Some(action),
        width,
    )
}

/// Offsets per operating mode, within the limits the driver reported.
fn gpu_clocks(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>) -> View {
    let vm = &model.gpu_clocks;
    let item_width = SettingsExpander::item_width(width);
    let reset = Button::new()
        .content(TextBlock::new().text(l10n::get("GpuClocks_Reset/Content")))
        .is_enabled(vm.overclocked)
        .on_click(cx.message(Msg::System(SystemMsg::ResetGpuClocks)));

    let mut items_header: Vec<View> = Vec::new();
    // Switched off by the engine after Windows stopped while the GPU was overclocked.
    if vm.turned_off_after_crash {
        items_header.push(info_bar::view(
            theme,
            Severity::Warning,
            l10n::get("GpuClocks_TurnedOffAfterCrash/Title"),
            l10n::get("GpuClocks_TurnedOffAfterCrash/Message"),
            None,
            item_width,
        ));
    }
    // The warning is asked here, never from an offset's spin button (issue #17).
    let enabled = theme::toggle(vm.enabled).on_toggled(crate::app::sync_callback(cx, |on: bool| {
        Msg::System(SystemMsg::Overclocking(on))
    }));
    items_header.push(
        SettingsCard::plain(l10n::get("GpuClocks_Enabled/Header"))
            .description(l10n::get("GpuClocks_Enabled/Description"))
            .content(enabled)
            .view(theme, item_width),
    );
    // The firmware's own overclock per mode (2024+ Predators), added to the offsets below.
    if vm.firmware_overclock {
        let follow = theme::toggle(vm.follow_firmware).on_toggled(crate::app::sync_callback(cx, |on: bool| {
            Msg::System(SystemMsg::FollowFirmware(on))
        }));
        items_header.push(
            SettingsCard::plain(l10n::get("GpuClocks_FollowFirmware/Header"))
                .description(l10n::get("GpuClocks_FollowFirmware/Description"))
                .content(follow)
                .view(theme, item_width),
        );
    }

    let items = vm
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let editable = vm.editable(row);
            let (core_min, core_max, memory_min, memory_max) = match row.limits {
                Some(l) => (
                    f64::from(l.core_min),
                    f64::from(l.core_max),
                    f64::from(l.memory_min),
                    f64::from(l.memory_max),
                ),
                // Wide enough to keep any saved value until the driver's limits are known.
                None => (-100_000.0, 100_000.0, -100_000.0, 100_000.0),
            };
            let core = NumberBox::new()
                .header(TextBlock::new().text(l10n::get("GpuClocks_Core/Header")))
                .min_width(140.0)
                .minimum(core_min)
                .maximum(core_max)
                .small_change(15.0)
                .spin_button_placement_mode(NumberBoxSpinButtonPlacementMode::Compact)
                .value(Some(row.core))
                .is_enabled(editable)
                .on_value_changed(crate::app::sync_callback(cx, move |value: Option<f64>| {
                    Msg::System(SystemMsg::GpuOffset(index, false, value))
                }));
            let memory = NumberBox::new()
                .header(TextBlock::new().text(l10n::get("GpuClocks_Memory/Header")))
                .min_width(140.0)
                .minimum(memory_min)
                .maximum(memory_max)
                .small_change(50.0)
                .spin_button_placement_mode(NumberBoxSpinButtonPlacementMode::Compact)
                .value(Some(row.memory))
                .is_enabled(editable)
                .on_value_changed(crate::app::sync_callback(cx, move |value: Option<f64>| {
                    Msg::System(SystemMsg::GpuOffset(index, true, value))
                }));
            let boxes = StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(12.0)
                .children((core, memory));
            let card = SettingsCard::plain(&row.name)
                .description(row.status.clone().unwrap_or_default())
                .content(boxes);
            KeyedView::new(format!("row-{}", row.name), card.item_view(theme, item_width))
        })
        .collect();

    let footer =
        theme::caption_muted(l10n::get("GpuClocks_Footer/Text"), theme).margin(Thickness::new(16.0, 8.0, 16.0, 12.0));
    let header = card("\u{EC4A}", "System_GpuClocks")
        .description(&vm.status)
        .content(reset);
    SettingsExpander::new(header)
        .items_header(items_header)
        .items(items)
        .items_footer(footer)
        .view(theme, width)
}

fn battery(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>, column: &mut Vec<View>) {
    let vm: &BatteryViewModel = &model.battery;
    if !vm.available() {
        return;
    }
    column.push(header("System_Battery/Text"));
    // Wear, as the battery reports it to Windows.
    if vm.health_available {
        let details = StackPanel::new()
            .horizontal_alignment(HorizontalAlignment::Right)
            .children((
                theme::body(&vm.health_cycles).horizontal_alignment(HorizontalAlignment::Right),
                theme::caption_muted(&vm.health_battery, theme).horizontal_alignment(HorizontalAlignment::Right),
            ));
        column.push(
            card("\u{EB51}", "System_BatteryHealth")
                .description(&vm.health_summary)
                .content(details)
                .view(theme, width),
        );
    }
    if vm.charge_limit_available {
        let switch = theme::toggle(vm.charge_limit)
            .is_enabled(!vm.calibrating)
            .on_toggled(crate::app::sync_callback(cx, |on: bool| {
                Msg::System(SystemMsg::ChargeLimit(on))
            }));
        column.push(
            card("\u{E83F}", "System_ChargeLimit")
                .enabled(!vm.calibrating)
                .content(switch)
                .view(theme, width),
        );
    }
    if vm.calibration_available {
        let mut parts: Vec<View> = Vec::new();
        if vm.calibrating {
            parts.push(
                theme::caption(&vm.calibration_status)
                    .vertical_alignment(VerticalAlignment::Center)
                    .into(),
            );
            parts.push(
                Button::new()
                    .content(TextBlock::new().text(l10n::get("System_CalibrationStop/Content")))
                    .on_click(cx.message(Msg::System(SystemMsg::StopCalibration)))
                    .into(),
            );
        } else {
            parts.push(
                Button::new()
                    .content(TextBlock::new().text(l10n::get("System_CalibrationStart/Content")))
                    .on_click(cx.message(Msg::System(SystemMsg::StartCalibration)))
                    .into(),
            );
        }
        let content = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(12.0)
            .children(parts);
        column.push(
            card("\u{E895}", "System_Calibration")
                .content(content)
                .view(theme, width),
        );
    }
    if vm.usb_charging_available {
        let floors = ComboBox::new()
            .items_source(BatteryViewModel::usb_floors())
            .selected_index(Some(vm.usb_floor_index))
            .min_width(200.0)
            .is_enabled(vm.usb_charging)
            .on_selection_changed(crate::app::sync_callback(cx, |index: Option<usize>| {
                Msg::System(SystemMsg::UsbFloor(index))
            }));
        let switch = theme::toggle(vm.usb_charging).on_toggled(crate::app::sync_callback(cx, |on: bool| {
            Msg::System(SystemMsg::UsbCharging(on))
        }));
        let content = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(12.0)
            .children((floors, switch));
        column.push(
            card("\u{E88E}", "System_UsbCharging")
                .content(content)
                .view(theme, width),
        );
    }
}

fn startup(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>, column: &mut Vec<View>) {
    let vm = &model.startup;
    if !vm.available() {
        return;
    }
    column.push(header("System_Startup/Text"));
    if vm.boot_animation_available {
        let toggled = crate::app::sync_callback(cx, |on: bool| Msg::System(SystemMsg::BootAnimation(on)));
        column.push(switch_card(
            "\u{E7E8}",
            "System_BootAnimation",
            vm.boot_animation,
            theme,
            width,
            toggled,
        ));
    }
    if vm.boot_logo_available {
        let mut parts: Vec<View> = Vec::new();
        if vm.custom_logo {
            let mut image = Image::new().max_width(160.0).height(48.0);
            if let Some(logo) = &vm.logo {
                image = image.source_data(EncodedImage::new(logo.clone()));
            }
            parts.push(image.into());
        } else {
            parts.push(
                theme::caption(l10n::get("System_BootLogoAcer/Text"))
                    .vertical_alignment(VerticalAlignment::Center)
                    .into(),
            );
        }
        if vm.custom_logo {
            parts.push(
                Button::new()
                    .content(TextBlock::new().text(l10n::get("System_BootLogoRestore/Content")))
                    .is_enabled(!vm.busy)
                    .on_click(cx.message(Msg::System(SystemMsg::RestoreLogo)))
                    .into(),
            );
        }
        parts.push(
            Button::new()
                .content(TextBlock::new().text(l10n::get("System_BootLogoChoose/Content")))
                .is_enabled(!vm.busy)
                .on_click(cx.message(Msg::System(SystemMsg::ChooseLogo)))
                .into(),
        );
        let content = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(12.0)
            .children(parts);
        column.push(
            SettingsCard::new("\u{E91B}", l10n::get("System_BootLogo/Header"))
                .description(&vm.boot_logo_description)
                .content(content)
                .view(theme, width),
        );
    }
}

fn power(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>, column: &mut Vec<View>) {
    let vm = &model.system;
    if !vm.power_plans_available {
        return;
    }
    column.push(header("System_Power/Text"));
    let combo = ComboBox::new()
        .items_source(vm.power_plans.iter().map(|plan| plan.name.clone()).collect::<Vec<_>>())
        .selected_index(vm.selected_power_plan)
        .min_width(220.0)
        .on_selection_changed(crate::app::sync_callback(cx, |index: Option<usize>| {
            Msg::System(SystemMsg::PowerPlan(index))
        }));
    column.push(card("\u{E945}", "System_PowerPlan").content(combo).view(theme, width));
}

/// The BIOS's own settings, once the user allows them in Settings; read from the BIOS each time this opens.
fn bios(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>, column: &mut Vec<View>) {
    let vm = &model.bios;
    if !vm.available {
        return;
    }
    column.push(header("System_Bios/Text"));
    column.push(restart_bar(vm.restart_pending, "System_BiosRestart", theme, width, cx));
    let item_width = SettingsExpander::item_width(width);
    let items = vm
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let can_change = vm.can_change(row);
            let content: View = if row.is_switch {
                theme::toggle(row.is_on())
                    .is_enabled(can_change)
                    .on_toggled(crate::app::sync_callback(cx, move |on: bool| {
                        Msg::System(SystemMsg::BiosSwitch(index, on))
                    }))
                    .into()
            } else if row.is_choice() {
                ComboBox::new()
                    .items_source(row.options.clone())
                    .selected_index(row.selected())
                    .min_width(200.0)
                    .is_enabled(can_change)
                    .on_selection_changed(crate::app::sync_callback(cx, move |option: Option<usize>| {
                        Msg::System(SystemMsg::BiosChoice(index, option))
                    }))
                    .into()
            } else {
                let button = |key: &str, msg: SystemMsg| {
                    Button::new()
                        .content(TextBlock::new().text(l10n::get(key)))
                        .is_enabled(can_change)
                        .on_click(cx.message(Msg::System(msg)))
                };
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children((
                        button("Bios_RemovePassword/Content", SystemMsg::BiosRemovePassword(index)),
                        button("Bios_SetPassword/Content", SystemMsg::BiosSetPassword(index)),
                    ))
                    .into()
            };
            let card = SettingsCard::plain(&row.name)
                .description(vm.description(row))
                .enabled(can_change)
                .content(content);
            KeyedView::new(format!("bios-{}", row.name), card.item_view(theme, item_width))
        })
        .collect();
    let defaults = |key: &str, user: bool| {
        Button::new()
            .content(TextBlock::new().text(l10n::get(key)))
            .is_enabled(vm.defaults_available())
            .on_click(cx.message(Msg::System(SystemMsg::BiosDefaults(user))))
    };
    let footer = StackPanel::new()
        .margin(Thickness::new(16.0, 8.0, 16.0, 12.0))
        .spacing(8.0)
        .children((
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .children((
                    defaults("Bios_LoadDefaults/Content", false),
                    defaults("Bios_LoadUserDefaults/Content", true),
                )),
            theme::caption_muted(l10n::get("BiosSettings_Footer/Text"), theme),
        ));
    let header = SettingsCard::new("\u{E713}", l10n::get("System_BiosSettings/Header")).description(&vm.status);
    let expander = SettingsExpander::new(header)
        .expanded(
            vm.expanded,
            crate::app::sync_callback(cx, |expanded: bool| Msg::System(SystemMsg::BiosExpanded(expanded))),
        )
        .items(items)
        .items_footer(footer);
    column.push(expander.view(theme, width));
}
