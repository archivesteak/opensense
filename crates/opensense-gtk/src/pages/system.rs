//! System page: keyboard & display switches, GPU Mode MUX & Overclocking, Battery health /
//! 80% charge limit / calibration / USB charging, Boot animation & Custom boot logo, and
//! lazy-loaded BIOS Settings expander.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use opensense_contract::bios::{BiosRisk, BiosSetting, BiosSettingKind};
use opensense_contract::boot::{BootLogoState, rules};
use opensense_contract::control::ModeKeyAction;
use opensense_contract::control::fan_speed::{DEFAULT_USB_CHARGING_FLOOR, USB_CHARGING_FLOORS};
use opensense_contract::hardware::{BatteryHealth, GpuMode, OperatingMode};

use crate::format;
use crate::localization::{self as l10n, names};
use crate::pages::{Action, ActionFn, clear_box};
use crate::session::Session;

const ALL_MODES: [OperatingMode; 5] = [
    OperatingMode::Eco,
    OperatingMode::Quiet,
    OperatingMode::Balanced,
    OperatingMode::Performance,
    OperatingMode::Turbo,
];

pub struct SystemViewState<'a> {
    pub session: &'a Session,
    pub battery_health: Option<&'a BatteryHealth>,
    pub boot_logo: &'a BootLogoState,
    pub boot_logo_busy: bool,
    pub gpu_restart_pending: bool,
    pub bios_settings: &'a [BiosSetting],
    pub bios_expanded: bool,
    pub bios_busy: bool,
    pub bios_restart_pending: bool,
    pub gpu_overclock_unlocked: bool,
}

struct LiveRefs {
    calibration_row: Option<(adw::ActionRow, gtk4::Button, Rc<Cell<bool>>)>,
    charge_limit_row: Option<adw::SwitchRow>,
    gpu_clocks_expander: Option<adw::ExpanderRow>,
}

pub struct SystemPage {
    scroll: gtk4::ScrolledWindow,
    content: gtk4::Box,
    live: RefCell<Option<LiveRefs>>,
    syncing: Rc<Cell<bool>>,
    on_action: ActionFn,
}

impl SystemPage {
    pub fn new(on_action: ActionFn) -> Self {
        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(14)
            .build();
        content.add_css_class("page-scroll-content");

        let clamp = adw::Clamp::builder()
            .maximum_size(840)
            .tightening_threshold(600)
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
            live: RefCell::new(None),
            syncing: Rc::new(Cell::new(false)),
            on_action,
        }
    }

    pub fn widget(&self) -> &gtk4::ScrolledWindow {
        &self.scroll
    }

    pub fn rebuild(&self, view: &SystemViewState<'_>) {
        clear_box(&self.content);
        self.syncing.set(true);
        let session = view.session;
        let caps = session.capabilities();
        let kb = &session.settings().keyboard;
        let kb_state = session.initial_keyboard();
        let profile = &session.settings().profile;
        let power = &session.settings().power;
        let fw = session.firmware();
        let latest = session.latest.as_ref();

        let mut calibration_row = None;
        let mut charge_limit_row = None;
        let mut gpu_clocks_expander = None;

        // Keyboard section
        let has_kb = caps.keyboard.backlight_auto_off()
            || caps.keyboard.windows_key
            || caps.keyboard.fn_lock
            || (caps.mode_key && caps.operating_modes.contains(&OperatingMode::Turbo));
        if has_kb {
            let group = adw::PreferencesGroup::builder()
                .title(l10n::get("System_Keyboard/Text"))
                .build();

            if caps.keyboard.backlight_auto_off() {
                let on = kb
                    .backlight_auto_off
                    .or(kb_state.and_then(|s| s.backlight_auto_off))
                    .unwrap_or(false);
                let row = adw::SwitchRow::builder()
                    .title(l10n::get("System_BacklightAutoOff/Header"))
                    .subtitle(l10n::get("System_BacklightAutoOff/Description"))
                    .active(on)
                    .build();
                let sync = Rc::clone(&self.syncing);
                let act = Rc::clone(&self.on_action);
                row.connect_active_notify(move |r| {
                    if !sync.get() {
                        act(Action::SetBacklightAutoOff(r.is_active()));
                    }
                });
                group.add(&row);
            }

            if caps.keyboard.windows_key {
                let on = kb.windows_key.or(kb_state.and_then(|s| s.windows_key)).unwrap_or(true);
                let row = adw::SwitchRow::builder()
                    .title(l10n::get("System_WindowsKey/Header"))
                    .subtitle(l10n::get("System_WindowsKey/Description"))
                    .active(on)
                    .build();
                let sync = Rc::clone(&self.syncing);
                let act = Rc::clone(&self.on_action);
                row.connect_active_notify(move |r| {
                    if !sync.get() {
                        act(Action::SetWindowsKey(r.is_active()));
                    }
                });
                group.add(&row);
            }

            if caps.keyboard.fn_lock {
                let on = kb.fn_lock.or(kb_state.and_then(|s| s.fn_lock)).unwrap_or(false);
                let row = adw::SwitchRow::builder()
                    .title(l10n::get("System_FnLock/Header"))
                    .active(on)
                    .build();
                let sync = Rc::clone(&self.syncing);
                let act = Rc::clone(&self.on_action);
                row.connect_active_notify(move |r| {
                    if !sync.get() {
                        act(Action::SetFnLock(r.is_active()));
                    }
                });
                group.add(&row);
            }

            if caps.mode_key && caps.operating_modes.contains(&OperatingMode::Turbo) {
                let model = gtk4::StringList::new(&[
                    l10n::get("System_ModeKeyCycle/Content"),
                    l10n::get("System_ModeKeyTurbo/Content"),
                ]);
                let sel = match profile.mode_key {
                    ModeKeyAction::Cycle => 0,
                    ModeKeyAction::TurboToggle => 1,
                };
                let row = adw::ComboRow::builder()
                    .title(l10n::get("System_ModeKey/Header"))
                    .subtitle(l10n::get("System_ModeKey/Description"))
                    .model(&model)
                    .selected(sel)
                    .build();
                let sync = Rc::clone(&self.syncing);
                let act = Rc::clone(&self.on_action);
                row.connect_selected_notify(move |r| {
                    if !sync.get() {
                        let action = if r.selected() == 1 {
                            ModeKeyAction::TurboToggle
                        } else {
                            ModeKeyAction::Cycle
                        };
                        act(Action::SetModeKey(action));
                    }
                });
                group.add(&row);
            }

            self.content.append(&group);
        }

        // Display section
        if caps.keyboard.lcd_overdrive {
            let group = adw::PreferencesGroup::builder()
                .title(l10n::get("System_Display/Text"))
                .build();
            let on = kb
                .lcd_overdrive
                .or(kb_state.and_then(|s| s.lcd_overdrive))
                .unwrap_or(false);
            let row = adw::SwitchRow::builder()
                .title(l10n::get("System_LcdOverdrive/Header"))
                .subtitle(l10n::get("System_LcdOverdrive/Description"))
                .active(on)
                .build();
            let sync = Rc::clone(&self.syncing);
            let act = Rc::clone(&self.on_action);
            row.connect_active_notify(move |r| {
                if !sync.get() {
                    act(Action::SetLcdOverdrive(r.is_active()));
                }
            });
            group.add(&row);
            self.content.append(&group);
        }

        // Graphics section (GPU MUX switch + GPU Overclocking)
        let clocks_telemetry = latest.and_then(|t| t.gpu_clocks);
        let has_gpu_clocks = clocks_telemetry.is_some();
        if caps.gpu_mode_switch || has_gpu_clocks {
            let group = adw::PreferencesGroup::builder()
                .title(l10n::get("System_Graphics/Text"))
                .build();

            if view.gpu_restart_pending {
                let banner = adw::Banner::builder()
                    .title(l10n::get("System_GpuRestart/Message"))
                    .revealed(true)
                    .build();
                self.content.append(&banner);
            }

            if caps.gpu_mode_switch {
                let row = adw::ActionRow::builder()
                    .title(l10n::get("System_GpuMode/Header"))
                    .subtitle(l10n::get("System_GpuMode/Description"))
                    .build();
                let linked = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .valign(gtk4::Align::Center)
                    .build();
                linked.add_css_class("linked");
                let current_mode = fw.and_then(|f| f.gpu_mode).unwrap_or(GpuMode::Hybrid);
                let mut modes = vec![
                    (GpuMode::Hybrid, l10n::get("System_GpuHybrid/Content")),
                    (GpuMode::Discrete, l10n::get("System_GpuDiscrete/Content")),
                ];
                if caps.gpu_mode_automatic {
                    modes.push((GpuMode::Automatic, l10n::get("System_GpuAutomatic/Content")));
                }
                let mut head: Option<gtk4::ToggleButton> = None;
                for (gm, label) in modes {
                    let btn = gtk4::ToggleButton::builder()
                        .label(label)
                        .active(current_mode == gm)
                        .build();
                    if let Some(ref h) = head {
                        btn.set_group(Some(h));
                    } else {
                        head = Some(btn.clone());
                    }
                    let sync = Rc::clone(&self.syncing);
                    let act = Rc::clone(&self.on_action);
                    btn.connect_toggled(move |b| {
                        if !sync.get() && b.is_active() {
                            act(Action::RequestGpuMode(gm));
                        }
                    });
                    linked.append(&btn);
                }
                row.add_suffix(&linked);
                group.add(&row);
            }

            if let Some(clocks) = clocks_telemetry {
                let oc = &profile.gpu_clocks;
                let per_mode = caps.has_operating_modes();
                let fw_offsets = if per_mode {
                    caps.ec_hid.as_ref().map(|e| &e.gpu_offsets)
                } else {
                    None
                };
                let has_fw_oc = fw_offsets.is_some_and(|m| !m.is_empty());

                let status_text = gpu_clock_status(&clocks);
                let exp = adw::ExpanderRow::builder()
                    .title(l10n::get("System_GpuClocks/Header"))
                    .subtitle(status_text)
                    .build();

                let any_offset = !oc.fixed.is_none() || oc.modes.values().any(|o| !o.is_none());
                let reset_btn = gtk4::Button::builder()
                    .label(l10n::get("GpuClocks_Reset/Content"))
                    .sensitive(any_offset)
                    .valign(gtk4::Align::Center)
                    .margin_end(6)
                    .build();
                reset_btn.add_css_class("pill");
                {
                    let act = Rc::clone(&self.on_action);
                    reset_btn.connect_clicked(move |_| act(Action::ResetGpuClocks));
                }
                exp.add_suffix(&reset_btn);

                if oc.turned_off_after_crash {
                    let warn_row = adw::ActionRow::builder()
                        .title(l10n::get("GpuClocks_TurnedOffAfterCrash/Title"))
                        .subtitle(l10n::get("GpuClocks_TurnedOffAfterCrash/Message"))
                        .build();
                    warn_row.add_css_class("warning");
                    exp.add_row(&warn_row);
                }

                let enable_row = adw::SwitchRow::builder()
                    .title(l10n::get("GpuClocks_Enabled/Header"))
                    .subtitle(l10n::get("GpuClocks_Enabled/Description"))
                    .active(oc.enabled)
                    .build();
                {
                    let sync = Rc::clone(&self.syncing);
                    let act = Rc::clone(&self.on_action);
                    enable_row.connect_active_notify(move |r| {
                        if !sync.get() {
                            act(Action::RequestOverclocking(r.is_active()));
                        }
                    });
                }
                exp.add_row(&enable_row);

                if has_fw_oc {
                    let follow_row = adw::SwitchRow::builder()
                        .title(l10n::get("GpuClocks_FollowFirmware/Header"))
                        .subtitle(l10n::get("GpuClocks_FollowFirmware/Description"))
                        .active(oc.follow_firmware)
                        .build();
                    let sync = Rc::clone(&self.syncing);
                    let act = Rc::clone(&self.on_action);
                    follow_row.connect_active_notify(move |r| {
                        if !sync.get() {
                            act(Action::SetFollowFirmwareClocks(r.is_active()));
                        }
                    });
                    exp.add_row(&follow_row);
                }

                let rows_modes: Vec<Option<OperatingMode>> = if per_mode {
                    ALL_MODES
                        .into_iter()
                        .filter(|m| caps.operating_modes.contains(m))
                        .map(Some)
                        .collect()
                } else {
                    vec![None]
                };

                let (core_min, core_max, mem_min, mem_max) = match clocks.limits {
                    Some(l) => (
                        f64::from(l.core_min),
                        f64::from(l.core_max),
                        f64::from(l.memory_min),
                        f64::from(l.memory_max),
                    ),
                    None => (-2000.0, 2000.0, -4000.0, 4000.0),
                };
                let editable = view.gpu_overclock_unlocked && oc.enabled && clocks.limits.is_some();

                for mode_opt in rows_modes {
                    let title = match mode_opt {
                        Some(m) => names::operating_mode(m),
                        None => l10n::get("GpuClocks_Always"),
                    };
                    let offsets = match mode_opt {
                        Some(m) => oc.modes.get(&m).copied().unwrap_or_default(),
                        None => oc.fixed,
                    };
                    let mut sub_parts = Vec::new();
                    if oc.follow_firmware
                        && let Some(m) = mode_opt
                        && let Some(acer) = fw_offsets.and_then(|f| f.get(&m))
                    {
                        sub_parts.push(l10n::format(
                            "GpuClocks_Firmware",
                            &[&format::signed(acer.core_mhz), &format::signed(acer.memory_mhz)],
                        ));
                    }
                    if per_mode && mode_opt.is_some() && mode_opt == latest.and_then(|t| t.operating_mode) {
                        sub_parts.push(l10n::get("GpuClocks_InUse").to_owned());
                    }

                    let core_row = adw::SpinRow::with_range(core_min, core_max, 15.0);
                    core_row.set_title(&format!("{title} — {}", l10n::get("GpuClocks_Core/Header")));
                    if !sub_parts.is_empty() {
                        core_row.set_subtitle(&sub_parts.join(" · "));
                    }
                    core_row.set_digits(0);
                    core_row.set_value(f64::from(offsets.core_mhz));
                    core_row.set_sensitive(editable);
                    {
                        let sync = Rc::clone(&self.syncing);
                        let act = Rc::clone(&self.on_action);
                        core_row.connect_value_notify(move |r| {
                            if !sync.get() {
                                act(Action::SetGpuOffset {
                                    mode: mode_opt,
                                    memory: false,
                                    value: r.value().round() as i32,
                                });
                            }
                        });
                    }
                    exp.add_row(&core_row);

                    let mem_row = adw::SpinRow::with_range(mem_min, mem_max, 50.0);
                    mem_row.set_title(&format!("{title} — {}", l10n::get("GpuClocks_Memory/Header")));
                    mem_row.set_digits(0);
                    mem_row.set_value(f64::from(offsets.memory_mhz));
                    mem_row.set_sensitive(editable);
                    {
                        let sync = Rc::clone(&self.syncing);
                        let act = Rc::clone(&self.on_action);
                        mem_row.connect_value_notify(move |r| {
                            if !sync.get() {
                                act(Action::SetGpuOffset {
                                    mode: mode_opt,
                                    memory: true,
                                    value: r.value().round() as i32,
                                });
                            }
                        });
                    }
                    exp.add_row(&mem_row);
                }

                let foot_row = adw::ActionRow::builder()
                    .subtitle(l10n::get("GpuClocks_Footer/Text"))
                    .build();
                exp.add_row(&foot_row);
                group.add(&exp);
                gpu_clocks_expander = Some(exp);
            }

            self.content.append(&group);
        }

        // Battery section
        let has_battery = caps.battery.charge_limit
            || caps.battery.calibration
            || caps.usb_charging
            || view.battery_health.is_some_and(|h| h.design_capacity > 0);
        if has_battery {
            let group = adw::PreferencesGroup::builder()
                .title(l10n::get("System_Battery/Text"))
                .build();

            if let Some(health) = view.battery_health.filter(|h| h.design_capacity > 0) {
                let pct = health.percent();
                let mut detail_parts = Vec::new();
                if health.relative {
                    detail_parts.push(l10n::format("BatteryHealth_CapacityRelative", &[&pct]));
                } else {
                    detail_parts.push(format!(
                        "{} of {} Wh",
                        format::decimal(f64::from(health.full_charge_capacity) / 1000.0, 1),
                        format::decimal(f64::from(health.design_capacity) / 1000.0, 1),
                    ));
                }
                if let Some(cycles) = health.cycle_count {
                    detail_parts.push(format!("{cycles} cycles"));
                }
                let model_text = [health.manufacturer.as_deref(), health.name.as_deref()]
                    .into_iter()
                    .flatten()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                if !model_text.is_empty() {
                    detail_parts.push(model_text);
                }

                let row = adw::ActionRow::builder()
                    .title(l10n::get("System_BatteryHealth/Header"))
                    .subtitle(detail_parts.join(" · "))
                    .build();
                let badge = battery_health_badge(pct);
                row.add_suffix(&badge);
                group.add(&row);
            }

            let calibrating = latest
                .and_then(|t| t.battery.as_ref())
                .and_then(|b| b.calibration_started)
                .is_some();

            if caps.battery.charge_limit {
                let on = power
                    .charge_limit
                    .or(fw.and_then(|f| f.charge_limit))
                    .unwrap_or(false);
                let row = adw::SwitchRow::builder()
                    .title(l10n::get("System_ChargeLimit/Header"))
                    .subtitle(l10n::get("System_ChargeLimit/Description"))
                    .active(on)
                    .sensitive(!calibrating)
                    .build();
                let sync = Rc::clone(&self.syncing);
                let act = Rc::clone(&self.on_action);
                row.connect_active_notify(move |r| {
                    if !sync.get() {
                        act(Action::SetChargeLimit(r.is_active()));
                    }
                });
                group.add(&row);
                charge_limit_row = Some(row);
            }

            if caps.battery.calibration {
                let sub = calibration_subtitle(latest.and_then(|t| t.battery.as_ref()))
                    .unwrap_or_else(|| l10n::get("System_Calibration/Description").to_owned());
                let row = adw::ActionRow::builder()
                    .title(l10n::get("System_Calibration/Header"))
                    .subtitle(sub)
                    .build();
                let btn = gtk4::Button::builder()
                    .label(l10n::get(if calibrating {
                        "System_CalibrationStop/Content"
                    } else {
                        "System_CalibrationStart/Content"
                    }))
                    .valign(gtk4::Align::Center)
                    .build();
                btn.add_css_class("pill");
                if calibrating {
                    btn.add_css_class("destructive-action");
                }
                let is_cal_flag = Rc::new(Cell::new(calibrating));
                let act = Rc::clone(&self.on_action);
                let flag_click = Rc::clone(&is_cal_flag);
                btn.connect_clicked(move |_| {
                    if flag_click.get() {
                        act(Action::StopCalibration);
                    } else {
                        act(Action::RequestStartCalibration);
                    }
                });
                row.add_suffix(&btn);
                group.add(&row);
                calibration_row = Some((row, btn, is_cal_flag));
            }

            if caps.usb_charging {
                let usb_on = power
                    .usb_charging
                    .map(|u| u.on)
                    .or_else(|| fw.and_then(|f| f.usb_charging).map(|u| u.on))
                    .unwrap_or(false);
                let usb_floor = power
                    .usb_charging
                    .map(|u| u.floor)
                    .or_else(|| fw.and_then(|f| f.usb_charging).and_then(|u| u.floor))
                    .unwrap_or(DEFAULT_USB_CHARGING_FLOOR);

                let sw_row = adw::SwitchRow::builder()
                    .title(l10n::get("System_UsbCharging/Header"))
                    .subtitle(l10n::get("System_UsbCharging/Description"))
                    .active(usb_on)
                    .build();
                {
                    let sync = Rc::clone(&self.syncing);
                    let act = Rc::clone(&self.on_action);
                    sw_row.connect_active_notify(move |r| {
                        if !sync.get() {
                            act(Action::SetUsbCharging {
                                on: Some(r.is_active()),
                                floor: None,
                            });
                        }
                    });
                }
                group.add(&sw_row);

                let floor_names: Vec<String> = USB_CHARGING_FLOORS
                    .iter()
                    .map(|fl| l10n::format("UsbCharging_Floor", &[fl]))
                    .collect();
                let refs: Vec<&str> = floor_names.iter().map(String::as_str).collect();
                let model = gtk4::StringList::new(&refs);
                let sel = USB_CHARGING_FLOORS
                    .iter()
                    .position(|&fl| fl == usb_floor)
                    .unwrap_or(0) as u32;
                let indent = gtk4::Box::builder().width_request(12).build();
                let floor_row = adw::ComboRow::builder()
                    .title("Battery threshold")
                    .subtitle("Stop charging USB devices below this battery level.")
                    .model(&model)
                    .selected(sel)
                    .sensitive(usb_on)
                    .build();
                floor_row.add_prefix(&indent);
                {
                    let sync = Rc::clone(&self.syncing);
                    let act = Rc::clone(&self.on_action);
                    floor_row.connect_selected_notify(move |r| {
                        if !sync.get()
                            && let Some(&fl) = USB_CHARGING_FLOORS.get(r.selected() as usize)
                        {
                            act(Action::SetUsbCharging {
                                on: None,
                                floor: Some(fl),
                            });
                        }
                    });
                }
                group.add(&floor_row);
            }

            self.content.append(&group);
        }

        // Startup section (Boot animation & sound + Custom Boot Logo)
        if caps.boot_animation || caps.custom_boot_logo {
            let group = adw::PreferencesGroup::builder()
                .title(l10n::get("System_Startup/Text"))
                .build();

            if caps.boot_animation {
                let on = fw.and_then(|f| f.boot_animation).unwrap_or(false);
                let row = adw::SwitchRow::builder()
                    .title(l10n::get("System_BootAnimation/Header"))
                    .subtitle(l10n::get("System_BootAnimation/Description"))
                    .active(on)
                    .build();
                let sync = Rc::clone(&self.syncing);
                let act = Rc::clone(&self.on_action);
                row.connect_active_notify(move |r| {
                    if !sync.get() {
                        act(Action::SetBootAnimation(r.is_active()));
                    }
                });
                group.add(&row);
            }

            if caps.custom_boot_logo {
                let mut desc = match view.boot_logo.screen {
                    Some(screen) => {
                        let max = rules::max_size(screen);
                        l10n::format("BootLogo_Description", &[&max.width, &max.height])
                    }
                    None => l10n::get("BootLogo_DescriptionAnySize").to_owned(),
                };
                if caps.custom_boot_logo_switch {
                    desc.push('\n');
                    desc.push_str(l10n::get("BootLogo_BiosDefaults"));
                }
                let row = adw::ActionRow::builder()
                    .title(l10n::get("System_BootLogo/Header"))
                    .subtitle(desc)
                    .build();

                let actions = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .spacing(8)
                    .valign(gtk4::Align::Center)
                    .build();

                if view.boot_logo.custom {
                    if let Some(ref raw) = view.boot_logo.image
                        && let Ok(tex) = gdk::Texture::from_bytes(&glib::Bytes::from(&raw[..]))
                    {
                        let pic = gtk4::Picture::for_paintable(&tex);
                        pic.set_content_fit(gtk4::ContentFit::Contain);
                        pic.set_size_request(120, 42);
                        pic.set_valign(gtk4::Align::Center);
                        pic.add_css_class("canvas-frame");
                        actions.append(&pic);
                    }
                    let restore_btn = gtk4::Button::builder()
                        .label(l10n::get("System_BootLogoRestore/Content"))
                        .sensitive(!view.boot_logo_busy)
                        .valign(gtk4::Align::Center)
                        .build();
                    restore_btn.add_css_class("pill");
                    let act = Rc::clone(&self.on_action);
                    restore_btn.connect_clicked(move |_| act(Action::RestoreBootLogo));
                    actions.append(&restore_btn);
                } else {
                    let lbl = gtk4::Label::builder()
                        .label(l10n::get("System_BootLogoAcer/Text"))
                        .valign(gtk4::Align::Center)
                        .build();
                    lbl.add_css_class("dim-label");
                    lbl.add_css_class("caption");
                    actions.append(&lbl);
                }

                let choose_btn = gtk4::Button::builder()
                    .label(l10n::get("System_BootLogoChoose/Content"))
                    .sensitive(!view.boot_logo_busy)
                    .valign(gtk4::Align::Center)
                    .build();
                choose_btn.add_css_class("pill");
                {
                    let act = Rc::clone(&self.on_action);
                    choose_btn.connect_clicked(move |_| act(Action::ChooseBootLogo));
                }
                actions.append(&choose_btn);
                row.add_suffix(&actions);
                group.add(&row);
            }

            self.content.append(&group);
        }

        // BIOS Settings lazy-loaded expander
        let bios_access = session.settings().bios;
        if caps.bios_settings && bios_access.enabled {
            if view.bios_restart_pending {
                let banner = adw::Banner::builder()
                    .title(l10n::get("System_BiosRestart/Message"))
                    .revealed(true)
                    .build();
                self.content.append(&banner);
            }

            let group = adw::PreferencesGroup::builder()
                .title(l10n::get("System_Bios/Text"))
                .build();
            let status = if view.bios_busy {
                l10n::get("Bios_StatusReading").to_owned()
            } else if !view.bios_expanded {
                l10n::get("Bios_StatusIdle").to_owned()
            } else if view.bios_settings.is_empty() {
                l10n::get("Bios_StatusNone").to_owned()
            } else {
                l10n::format("Bios_StatusCount", &[&view.bios_settings.len()])
            };

            let exp = adw::ExpanderRow::builder()
                .title(l10n::get("System_BiosSettings/Header"))
                .subtitle(status)
                .expanded(view.bios_expanded)
                .build();
            {
                let sync = Rc::clone(&self.syncing);
                let act = Rc::clone(&self.on_action);
                exp.connect_expanded_notify(move |r| {
                    if !sync.get() {
                        act(Action::BiosExpanded(r.is_expanded()));
                    }
                });
            }

            for setting in view.bios_settings {
                let allowed = bios_access.allows(setting.risk) && !view.bios_busy;
                let dangerous = setting.risk == BiosRisk::Dangerous;
                let sub = match setting.risk {
                    BiosRisk::Dangerous if bios_access.allows(setting.risk) => {
                        l10n::get("Bios_Dangerous")
                    }
                    BiosRisk::Dangerous => l10n::get("Bios_DangerousLocked"),
                    _ => "",
                };
                let risk_badge = bios_risk_badge(setting.risk);

                if setting.kind == BiosSettingKind::Password {
                    let row = adw::ActionRow::builder()
                        .title(&setting.name)
                        .subtitle(sub)
                        .sensitive(allowed)
                        .build();
                    let btn_box = gtk4::Box::builder()
                        .orientation(gtk4::Orientation::Horizontal)
                        .spacing(8)
                        .valign(gtk4::Align::Center)
                        .build();
                    let rm_btn = gtk4::Button::builder()
                        .label(l10n::get("Bios_RemovePassword/Content"))
                        .sensitive(allowed)
                        .valign(gtk4::Align::Center)
                        .build();
                    rm_btn.add_css_class("pill");
                    {
                        let act = Rc::clone(&self.on_action);
                        let name = setting.name.clone();
                        rm_btn.connect_clicked(move |_| act(Action::RemoveBiosPassword(name.clone())));
                    }
                    let set_btn = gtk4::Button::builder()
                        .label(l10n::get("Bios_SetPassword/Content"))
                        .sensitive(allowed)
                        .valign(gtk4::Align::Center)
                        .build();
                    set_btn.add_css_class("pill");
                    {
                        let act = Rc::clone(&self.on_action);
                        let name = setting.name.clone();
                        set_btn.connect_clicked(move |_| act(Action::RequestSetBiosPassword(name.clone())));
                    }
                    btn_box.append(&rm_btn);
                    btn_box.append(&set_btn);
                    row.add_suffix(&risk_badge);
                    row.add_suffix(&btn_box);
                    exp.add_row(&row);
                } else if setting.options.len() == 2
                    && setting.options.iter().any(|o| o == "Disabled")
                    && setting.options.iter().any(|o| o == "Enabled")
                {
                    let row = adw::ActionRow::builder()
                        .title(&setting.name)
                        .subtitle(sub)
                        .sensitive(allowed)
                        .build();
                    let sw = gtk4::Switch::builder()
                        .active(setting.current == "Enabled")
                        .valign(gtk4::Align::Center)
                        .sensitive(allowed)
                        .build();
                    let sync = Rc::clone(&self.syncing);
                    let act = Rc::clone(&self.on_action);
                    let name = setting.name.clone();
                    sw.connect_active_notify(move |s| {
                        if !sync.get() {
                            act(Action::SetBiosSetting {
                                name: name.clone(),
                                value: if s.is_active() { "Enabled" } else { "Disabled" }.to_owned(),
                                dangerous,
                            });
                        }
                    });
                    row.add_suffix(&risk_badge);
                    row.add_suffix(&sw);
                    row.set_activatable_widget(Some(&sw));
                    exp.add_row(&row);
                } else {
                    let refs: Vec<&str> = setting.options.iter().map(String::as_str).collect();
                    let model = gtk4::StringList::new(&refs);
                    let sel = setting
                        .options
                        .iter()
                        .position(|o| o == &setting.current)
                        .unwrap_or(0) as u32;
                    let row = adw::ActionRow::builder()
                        .title(&setting.name)
                        .subtitle(sub)
                        .sensitive(allowed)
                        .build();
                    let dropdown = gtk4::DropDown::builder()
                        .model(&model)
                        .selected(sel)
                        .valign(gtk4::Align::Center)
                        .sensitive(allowed)
                        .build();
                    dropdown.add_css_class("flat");
                    let opts = setting.options.clone();
                    let name = setting.name.clone();
                    let sync = Rc::clone(&self.syncing);
                    let act = Rc::clone(&self.on_action);
                    dropdown.connect_selected_notify(move |dd| {
                        if !sync.get()
                            && let Some(val) = opts.get(dd.selected() as usize)
                        {
                            act(Action::SetBiosSetting {
                                name: name.clone(),
                                value: val.clone(),
                                dangerous,
                            });
                        }
                    });
                    row.add_suffix(&risk_badge);
                    row.add_suffix(&dropdown);
                    exp.add_row(&row);
                }
            }

            // Load Defaults footer row
            let can_defaults = bios_access.dangerous && !view.bios_busy;
            let defaults_row = adw::ActionRow::builder()
                .subtitle(l10n::get("BiosSettings_Footer/Text"))
                .build();
            let def_box = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(8)
                .valign(gtk4::Align::Center)
                .build();
            let def_btn = gtk4::Button::builder()
                .label(l10n::get("Bios_LoadDefaults/Content"))
                .sensitive(can_defaults)
                .valign(gtk4::Align::Center)
                .build();
            def_btn.add_css_class("pill");
            {
                let act = Rc::clone(&self.on_action);
                def_btn.connect_clicked(move |_| act(Action::RequestLoadBiosDefaults(false)));
            }
            let user_def_btn = gtk4::Button::builder()
                .label(l10n::get("Bios_LoadUserDefaults/Content"))
                .sensitive(can_defaults)
                .valign(gtk4::Align::Center)
                .build();
            user_def_btn.add_css_class("pill");
            {
                let act = Rc::clone(&self.on_action);
                user_def_btn.connect_clicked(move |_| act(Action::RequestLoadBiosDefaults(true)));
            }
            def_box.append(&def_btn);
            def_box.append(&user_def_btn);
            defaults_row.add_suffix(&def_box);
            exp.add_row(&defaults_row);

            group.add(&exp);
            self.content.append(&group);
        }

        // Empty hint when no optional hardware controls are present
        if self.content.first_child().is_none() {
            let empty = adw::StatusPage::builder()
                .icon_name("preferences-system-symbolic")
                .title(l10n::get("System_Title/Text"))
                .build();
            self.content.append(&empty);
        }

        *self.live.borrow_mut() = Some(LiveRefs {
            calibration_row,
            charge_limit_row,
            gpu_clocks_expander,
        });
        self.syncing.set(false);
    }

    pub fn update_telemetry(&self, session: &Session) {
        let borrow = self.live.borrow();
        let Some(refs) = borrow.as_ref() else {
            return;
        };
        let Some(t) = session.latest.as_ref() else {
            return;
        };
        let calibrating = t.battery.as_ref().and_then(|b| b.calibration_started).is_some();
        if let Some(ref row) = refs.charge_limit_row {
            row.set_sensitive(!calibrating);
        }
        if let Some((row, btn, flag)) = &refs.calibration_row {
            flag.set(calibrating);
            if let Some(sub) = calibration_subtitle(t.battery.as_ref()) {
                row.set_subtitle(&sub);
                btn.set_label(l10n::get("System_CalibrationStop/Content"));
                btn.add_css_class("destructive-action");
            } else {
                row.set_subtitle(l10n::get("System_Calibration/Description"));
                btn.set_label(l10n::get("System_CalibrationStart/Content"));
                btn.remove_css_class("destructive-action");
            }
        }
        if let (Some(exp), Some(clocks)) = (&refs.gpu_clocks_expander, t.gpu_clocks) {
            exp.set_subtitle(&gpu_clock_status(&clocks));
        }
    }
}

fn battery_health_badge(percent: i32) -> gtk4::Label {
    let badge = gtk4::Label::builder()
        .label(format!("{percent}%"))
        .valign(gtk4::Align::Center)
        .build();
    badge.add_css_class("status-badge");
    badge.add_css_class("numeric");
    if percent >= 80 {
        badge.add_css_class("status-badge-ok");
    } else if percent >= 60 {
        badge.add_css_class("status-badge-warn");
    } else {
        badge.add_css_class("status-badge-danger");
    }
    badge
}

fn bios_risk_badge(risk: BiosRisk) -> gtk4::Label {
    let (label, class) = match risk {
        BiosRisk::Dangerous => ("Dangerous", "status-badge-danger"),
        _ => ("Safe", "status-badge-ok"),
    };
    let badge = gtk4::Label::builder()
        .label(label)
        .valign(gtk4::Align::Center)
        .margin_end(6)
        .build();
    badge.add_css_class("status-badge");
    badge.add_css_class(class);
    badge
}

fn calibration_subtitle(battery: Option<&opensense_contract::control::BatteryTelemetry>) -> Option<String> {
    let battery = battery?;
    let started = battery.calibration_started?;
    let since = format::short_time(started);
    Some(match (battery.charging, battery.percent) {
        (Some(true), Some(pct)) => l10n::format("Calibration_Charging", &[&since, &pct]),
        (Some(false), Some(pct)) => l10n::format("Calibration_Discharging", &[&since, &pct]),
        _ => l10n::format("Calibration_Running", &[&since]),
    })
}

fn gpu_clock_status(clocks: &opensense_contract::control::GpuClockTelemetry) -> String {
    match (clocks.limits, clocks.target, clocks.applied) {
        (None, _, _) => l10n::get("GpuClocks_WaitingForLimits").to_owned(),
        (_, None, _) => l10n::get("GpuClocks_Description").to_owned(),
        (_, _, None) => l10n::get("GpuClocks_Pending").to_owned(),
        (_, Some(target), Some(applied)) if applied == target => l10n::format(
            "GpuClocks_Applied",
            &[&format::signed(target.core_mhz), &format::signed(target.memory_mhz)],
        ),
        _ => l10n::get("GpuClocks_NotApplied").to_owned(),
    }
}
