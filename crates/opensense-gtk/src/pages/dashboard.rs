//! Dashboard page: 3-row 2-column layout matching Windows OpenSense (`banner.png`) and GNOME HIG:
//! - Row 1: CPU temperature & GPU temperature cards with embedded thermal-gradient sparklines.
//! - Row 2: Horizontal Fan cards with big tabular RPM readouts and metallic 9-blade FanGauge rotors.
//! - Row 3: Cooling & Performance control cards (with Power source and System temperature footer).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use gtk4::prelude::*;
use libadwaita as adw;
use opensense_contract::control::{FanControlMode, PowerLimit, mode_policy};
use opensense_contract::hardware::{FanId, OperatingMode, SensorId};

use crate::format::{self, HistoryBuffer, temperature_scale};
use crate::localization::{self as l10n, names};
use crate::pages::{Action, ActionFn, clear_box};
use crate::session::Session;
use crate::widgets::fan_gauge::FanGauge;
use crate::widgets::history_chart::SparklineChart;

const SPARK_SAMPLES: usize = 90;

const ALL_MODES: [OperatingMode; 5] = [
    OperatingMode::Eco,
    OperatingMode::Quiet,
    OperatingMode::Balanced,
    OperatingMode::Performance,
    OperatingMode::Turbo,
];

const FAN_MODES: [FanControlMode; 3] = [FanControlMode::Auto, FanControlMode::Max, FanControlMode::Custom];

struct SparkHistory {
    cpu_temp: HistoryBuffer,
    cpu_load: HistoryBuffer,
    gpu_temp: HistoryBuffer,
    gpu_load: HistoryBuffer,
}

impl SparkHistory {
    fn new() -> Self {
        Self {
            cpu_temp: HistoryBuffer::new(SPARK_SAMPLES),
            cpu_load: HistoryBuffer::new(SPARK_SAMPLES),
            gpu_temp: HistoryBuffer::new(SPARK_SAMPLES),
            gpu_load: HistoryBuffer::new(SPARK_SAMPLES),
        }
    }
}

struct FanRefs {
    gauge: FanGauge,
    rpm_label: gtk4::Label,
    unit_label: gtk4::Label,
    behavior_label: gtk4::Label,
}

struct LiveRefs {
    failsafe_banner: adw::Banner,
    cpu_temp_label: gtk4::Label,
    cpu_dot: gtk4::Box,
    cpu_detail: gtk4::Label,
    cpu_spark: SparklineChart,
    gpu_temp_label: Option<gtk4::Label>,
    gpu_dot: Option<gtk4::Box>,
    gpu_detail: Option<gtk4::Label>,
    gpu_spark: Option<SparklineChart>,
    fans: BTreeMap<FanId, FanRefs>,
    fan_mode_group: Option<gtk4::Box>,
    fan_mode_buttons: Vec<(FanControlMode, gtk4::ToggleButton)>,
    fan_mode_desc: gtk4::Label,
    fan_lock_row: gtk4::Box,
    fan_lock_label: gtk4::Label,
    cool_boost_switch: Option<gtk4::Switch>,
    mode_buttons: Vec<(OperatingMode, gtk4::ToggleButton)>,
    mode_desc: gtk4::Label,
    mode_note: gtk4::Label,
    power_value: gtk4::Label,
    sys_temp_label: Option<gtk4::Label>,
    sys_dot: Option<gtk4::Box>,
}

pub struct DashboardPage {
    scroll: gtk4::ScrolledWindow,
    content: gtk4::Box,
    live: RefCell<Option<LiveRefs>>,
    history: RefCell<SparkHistory>,
    syncing: Rc<Cell<bool>>,
    animations_paused: Cell<bool>,
    on_action: ActionFn,
}

impl DashboardPage {
    pub fn new(on_action: ActionFn) -> Self {
        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(14)
            .build();
        content.add_css_class("page-scroll-content");

        let clamp = adw::Clamp::builder()
            .maximum_size(1060)
            .tightening_threshold(720)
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
            history: RefCell::new(SparkHistory::new()),
            syncing: Rc::new(Cell::new(false)),
            animations_paused: Cell::new(false),
            on_action,
        }
    }

    pub fn widget(&self) -> &gtk4::ScrolledWindow {
        &self.scroll
    }

    pub fn set_animations_paused(&self, paused: bool) {
        self.animations_paused.set(paused);
        if let Some(refs) = self.live.borrow().as_ref() {
            for fan in refs.fans.values() {
                fan.gauge.set_animations_paused(paused);
            }
        }
    }

    pub fn rebuild(&self, session: &Session, fahrenheit: bool) {
        clear_box(&self.content);
        let caps = session.capabilities();
        let latest = session.latest.as_ref();
        let profile = &session.settings().profile;
        let paused = self.animations_paused.get();

        // Failsafe warning banner (hidden unless firmware failsafe is active)
        let failsafe_banner = adw::Banner::builder()
            .title(l10n::get("Dashboard_Failsafe/Message"))
            .revealed(latest.is_some_and(|t| t.failsafe))
            .build();
        self.content.append(&failsafe_banner);

        // Row 1: 2 equal-width Thermal Cards side-by-side (CPU temperature | GPU temperature)
        let has_gpu = session.gpu_name().is_some()
            || latest.is_some_and(|t| t.gpu_temperature.is_some() || t.gpu_asleep);
        let has_sys = latest.is_some_and(|t| t.system_temperature.is_some())
            || caps.has(SensorId::SystemTemperature);

        let thermals_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .homogeneous(true)
            .spacing(16)
            .build();

        let (cpu_card, cpu_temp_label, cpu_dot, cpu_detail, cpu_spark) =
            build_temp_card(l10n::get("Dashboard_CpuTemperature/Text"));
        thermals_row.append(&cpu_card);

        let (gpu_temp_label, gpu_dot, gpu_detail, gpu_spark) = if has_gpu {
            let (card, lbl, dot, det, sp) = build_temp_card(l10n::get("Dashboard_GpuTemperature/Text"));
            thermals_row.append(&card);
            (Some(lbl), Some(dot), Some(det), Some(sp))
        } else {
            (None, None, None, None)
        };

        // Restore rolling sparklines across rebuilds (e.g. mode toggles)
        {
            let hist = self.history.borrow();
            cpu_spark.replace_history(&hist.cpu_temp, &hist.cpu_load, fahrenheit);
            if let Some(ref sp) = gpu_spark {
                sp.replace_history(&hist.gpu_temp, &hist.gpu_load, fahrenheit);
            }
        }
        self.content.append(&thermals_row);

        // Row 2: equal-width horizontal Fan Cards (3-up for triple-fan laptops so Cooling & Performance stay above the fold)
        let mut fan_refs = BTreeMap::new();
        if !caps.fans.is_empty() {
            let cols = if caps.fans.len() == 3 { 3 } else { 2 };
            let compact = cols == 3;
            let gauge_size = if compact { 88 } else { 108 };
            let fans_grid = gtk4::Grid::builder()
                .column_homogeneous(true)
                .column_spacing(14)
                .row_spacing(14)
                .build();

            let single_fan = caps.fans.len() == 1;
            for (idx, fan) in caps.fans.iter().enumerate() {
                let (card, frefs) = build_fan_card(names::fan(fan.id, &caps.fans), gauge_size, compact, paused);
                let col = (idx % cols) as i32;
                let row = (idx / cols) as i32;
                let span = if single_fan { 2 } else { 1 };
                fans_grid.attach(&card, col, row, span, 1);
                fan_refs.insert(fan.id, frefs);
            }
            self.content.append(&fans_grid);
        }

        // Row 3: 2 equal-width Control Cards side-by-side (Cooling | Performance)
        let has_cooling = !caps.controllable_fans().is_empty() || caps.cool_boost;
        let limit = latest.map(|t| t.power_limit).unwrap_or_default();
        let rules = caps.mode_rules();
        let allowed_modes = mode_policy::allowed(&caps.operating_modes, limit, rules);
        let supported_modes: Vec<OperatingMode> = ALL_MODES
            .into_iter()
            .filter(|m| caps.operating_modes.contains(m))
            .collect();

        let controls_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .homogeneous(true)
            .spacing(16)
            .build();

        // Left card: Cooling
        let mut fan_mode_group = None;
        let mut fan_mode_buttons = Vec::new();
        let fan_mode_desc = gtk4::Label::builder().xalign(0.0).wrap(true).build();
        fan_mode_desc.add_css_class("dim-label");
        fan_mode_desc.add_css_class("caption");

        let fan_lock_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .visible(false)
            .build();
        let lock_icon = gtk4::Image::from_icon_name("changes-prevent-symbolic");
        lock_icon.set_pixel_size(14);
        lock_icon.add_css_class("accent");
        let fan_lock_label = gtk4::Label::builder().xalign(0.0).wrap(true).build();
        fan_lock_label.add_css_class("caption");
        fan_lock_label.add_css_class("accent");
        fan_lock_row.append(&lock_icon);
        fan_lock_row.append(&fan_lock_label);

        let mut cool_boost_switch = None;

        if has_cooling {
            let card = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(12)
                .valign(gtk4::Align::Fill)
                .build();
            card.add_css_class("card");
            card.add_css_class("section-card");

            let hdr = gtk4::Label::builder()
                .label(l10n::get("Dashboard_Cooling/Text"))
                .xalign(0.0)
                .build();
            hdr.add_css_class("title-4");
            card.append(&hdr);

            if !caps.controllable_fans().is_empty() {
                let locked = latest.is_some_and(|t| t.fan_lock.is_some());
                let linked = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .homogeneous(true)
                    .sensitive(!locked)
                    .build();
                linked.add_css_class("linked");

                let mut group_head: Option<gtk4::ToggleButton> = None;
                for fm in FAN_MODES {
                    let btn = gtk4::ToggleButton::builder()
                        .label(names::fan_mode(fm))
                        .active(profile.mode == fm)
                        .build();
                    if let Some(ref head) = group_head {
                        btn.set_group(Some(head));
                    } else {
                        group_head = Some(btn.clone());
                    }
                    let sync = Rc::clone(&self.syncing);
                    let act = Rc::clone(&self.on_action);
                    btn.connect_toggled(move |b| {
                        if !sync.get() && b.is_active() {
                            act(Action::SetFanMode(fm));
                        }
                    });
                    linked.append(&btn);
                    fan_mode_buttons.push((fm, btn));
                }
                card.append(&linked);
                card.append(&fan_mode_desc);
                card.append(&fan_lock_row);
                fan_mode_group = Some(linked);
            }

            if caps.cool_boost {
                let spacer = gtk4::Box::builder().vexpand(true).build();
                card.append(&spacer);

                let sep = gtk4::Separator::new(gtk4::Orientation::Horizontal);
                sep.set_margin_top(2);
                card.append(&sep);

                let row = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .spacing(12)
                    .build();
                let label_col = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Vertical)
                    .spacing(2)
                    .hexpand(true)
                    .build();
                let lbl = gtk4::Label::builder()
                    .label("CoolBoost")
                    .xalign(0.0)
                    .build();
                lbl.add_css_class("heading");
                let sub = gtk4::Label::builder()
                    .label(l10n::get("Dashboard_CoolBoost/Text"))
                    .xalign(0.0)
                    .wrap(true)
                    .build();
                sub.add_css_class("dim-label");
                sub.add_css_class("caption");
                label_col.append(&lbl);
                label_col.append(&sub);

                let cb_on = profile
                    .cool_boost
                    .or_else(|| session.firmware().and_then(|f| f.cool_boost))
                    .unwrap_or(false);
                let sw = gtk4::Switch::builder()
                    .active(cb_on)
                    .valign(gtk4::Align::Center)
                    .build();
                let sync = Rc::clone(&self.syncing);
                let act = Rc::clone(&self.on_action);
                sw.connect_state_set(move |_, active| {
                    if !sync.get() {
                        act(Action::SetCoolBoost(active));
                    }
                    gtk4::glib::Propagation::Proceed
                });
                row.append(&label_col);
                row.append(&sw);
                card.append(&row);
                cool_boost_switch = Some(sw);
            }

            controls_row.append(&card);
        }

        // Right card: Performance (+ bottom Power source / System temperature metadata footer)
        let mut mode_buttons = Vec::new();
        let mode_desc = gtk4::Label::builder().xalign(0.0).wrap(true).build();
        mode_desc.add_css_class("dim-label");
        mode_desc.add_css_class("caption");
        let mode_note = gtk4::Label::builder().xalign(0.0).wrap(true).visible(false).build();
        mode_note.add_css_class("caption");
        mode_note.add_css_class("warning");

        let power_value = gtk4::Label::builder()
            .label(l10n::get("PowerSource_PluggedIn"))
            .xalign(0.0)
            .build();
        power_value.add_css_class("heading");
        power_value.add_css_class("numeric");

        let (sys_temp_label, sys_dot) = {
            let card = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(12)
                .valign(gtk4::Align::Fill)
                .build();
            card.add_css_class("card");
            card.add_css_class("section-card");

            let hdr = gtk4::Label::builder()
                .label(l10n::get("Dashboard_Performance/Text"))
                .xalign(0.0)
                .build();
            hdr.add_css_class("title-4");
            card.append(&hdr);

            if !supported_modes.is_empty() {
                let linked = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .build();
                linked.add_css_class("linked");

                let selected_mode = mode_policy::target(profile, &caps.operating_modes, limit, rules)
                    .or_else(|| session.firmware().and_then(|f| f.operating_mode));

                let mut group_head: Option<gtk4::ToggleButton> = None;
                for mode in &supported_modes {
                    let is_allowed = allowed_modes.contains(mode);
                    let btn = gtk4::ToggleButton::builder()
                        .label(names::operating_mode(*mode))
                        .active(selected_mode == Some(*mode))
                        .sensitive(is_allowed)
                        .hexpand(true)
                        .build();
                    if let Some(ref head) = group_head {
                        btn.set_group(Some(head));
                    } else {
                        group_head = Some(btn.clone());
                    }
                    let sync = Rc::clone(&self.syncing);
                    let act = Rc::clone(&self.on_action);
                    let m = *mode;
                    btn.connect_toggled(move |b| {
                        if !sync.get() && b.is_active() {
                            act(Action::SetOperatingMode(m));
                        }
                    });
                    linked.append(&btn);
                    mode_buttons.push((*mode, btn));
                }
                card.append(&linked);
                card.append(&mode_desc);
                card.append(&mode_note);
            }

            // Push metadata footer flush to the bottom of the card
            let spacer = gtk4::Box::builder().vexpand(true).build();
            card.append(&spacer);

            let sep = gtk4::Separator::new(gtk4::Orientation::Horizontal);
            sep.set_margin_top(2);
            card.append(&sep);

            let footer = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(28)
                .build();

            let power_col = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(2)
                .build();
            let power_cap = gtk4::Label::builder()
                .label(l10n::get("Dashboard_PowerSource/Text"))
                .xalign(0.0)
                .build();
            power_cap.add_css_class("dim-label");
            power_cap.add_css_class("caption");
            power_col.append(&power_cap);
            power_col.append(&power_value);
            footer.append(&power_col);

            let sys_pair = if has_sys {
                let sys_col = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Vertical)
                    .spacing(2)
                    .build();
                let sys_cap = gtk4::Label::builder()
                    .label(l10n::get("Dashboard_SystemTemperature/Text"))
                    .xalign(0.0)
                    .build();
                sys_cap.add_css_class("dim-label");
                sys_cap.add_css_class("caption");

                let sys_val_row = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .spacing(6)
                    .build();
                let sys_lbl = gtk4::Label::builder().label("--").xalign(0.0).build();
                sys_lbl.add_css_class("heading");
                sys_lbl.add_css_class("numeric");
                let dot = gtk4::Box::builder().valign(gtk4::Align::Center).build();
                dot.add_css_class("temp-dot");
                dot.add_css_class("temp-unknown");
                sys_val_row.append(&sys_lbl);
                sys_val_row.append(&dot);

                sys_col.append(&sys_cap);
                sys_col.append(&sys_val_row);
                footer.append(&sys_col);
                (Some(sys_lbl), Some(dot))
            } else {
                (None, None)
            };

            card.append(&footer);
            controls_row.append(&card);
            sys_pair
        };

        self.content.append(&controls_row);

        *self.live.borrow_mut() = Some(LiveRefs {
            failsafe_banner,
            cpu_temp_label,
            cpu_dot,
            cpu_detail,
            cpu_spark,
            gpu_temp_label,
            gpu_dot,
            gpu_detail,
            gpu_spark,
            fans: fan_refs,
            fan_mode_group,
            fan_mode_buttons,
            fan_mode_desc,
            fan_lock_row,
            fan_lock_label,
            cool_boost_switch,
            mode_buttons,
            mode_desc,
            mode_note,
            power_value,
            sys_temp_label,
            sys_dot,
        });

        let should_seed = self.history.borrow().cpu_temp.len() == 0;
        self.apply_telemetry(session, fahrenheit, should_seed);
    }

    pub fn update_telemetry(&self, session: &Session, fahrenheit: bool) {
        self.apply_telemetry(session, fahrenheit, true);
    }

    fn apply_telemetry(&self, session: &Session, fahrenheit: bool, record_sample: bool) {
        let borrow = self.live.borrow();
        let Some(refs) = borrow.as_ref() else {
            return;
        };
        let caps = session.capabilities();
        let profile = &session.settings().profile;
        let Some(t) = session.latest.as_ref() else {
            refs.power_value.set_text(l10n::get("PowerSource_PluggedIn"));
            return;
        };

        self.syncing.set(true);

        refs.failsafe_banner.set_revealed(t.failsafe);

        // CPU temperature card
        refs.cpu_temp_label
            .set_text(&format::temperature(t.cpu_temperature, fahrenheit));
        update_temp_dot(&refs.cpu_dot, t.cpu_temperature);
        refs.cpu_detail.set_text(&l10n::format(
            "Dashboard_LoadDetail",
            &[
                &format::percent(t.cpu_load),
                &session.cpu_name().unwrap_or(""),
            ],
        ));
        refs.cpu_spark.set_fahrenheit(fahrenheit);

        // GPU temperature card
        if let (Some(lbl), Some(dot), Some(det), Some(sp)) = (
            &refs.gpu_temp_label,
            &refs.gpu_dot,
            &refs.gpu_detail,
            &refs.gpu_spark,
        ) {
            if t.gpu_asleep {
                lbl.set_text(l10n::get("Gpu_Idle"));
                lbl.add_css_class("dim-label");
                update_temp_dot(dot, None);
                det.set_text(&l10n::format(
                    "Dashboard_AsleepDetail",
                    &[&session.gpu_name().unwrap_or("")],
                ));
            } else {
                lbl.set_text(&format::temperature(t.gpu_temperature, fahrenheit));
                lbl.remove_css_class("dim-label");
                update_temp_dot(dot, t.gpu_temperature);
                det.set_text(&l10n::format(
                    "Dashboard_LoadDetail",
                    &[
                        &format::percent(t.gpu_load),
                        &session.gpu_name().unwrap_or(""),
                    ],
                ));
            }
            sp.set_fahrenheit(fahrenheit);
        }

        // Record & push sparkline samples
        if record_sample {
            let gpu_sample = if t.gpu_asleep { None } else { t.gpu_temperature };
            let gpu_load = if t.gpu_asleep { None } else { t.gpu_load };
            {
                let mut hist = self.history.borrow_mut();
                hist.cpu_temp.add(t.cpu_temperature);
                hist.cpu_load.add(t.cpu_load);
                hist.gpu_temp.add(gpu_sample);
                hist.gpu_load.add(gpu_load);
            }
            refs.cpu_spark.push(t.cpu_temperature, t.cpu_load);
            if let Some(ref sp) = refs.gpu_spark {
                sp.push(gpu_sample, gpu_load);
            }
        }

        // Fan cards
        for fan in &t.fans {
            if let Some(fref) = refs.fans.get(&fan.id) {
                fref.gauge.update(fan.rpm, fan.boost_percent);
                fref.rpm_label.set_text(&format::rpm_number(fan.rpm));
                fref.unit_label.set_visible(fan.rpm.is_some());
                fref.behavior_label
                    .set_text(&names::fan_behavior(fan.behavior, fan.boost_percent));
            }
        }

        // Cooling controls sync
        if let Some(ref group) = refs.fan_mode_group {
            group.set_sensitive(t.fan_lock.is_none());
        }
        for (fm, btn) in &refs.fan_mode_buttons {
            btn.set_active(profile.mode == *fm);
        }
        refs.fan_mode_desc
            .set_text(names::fan_mode_description(profile.mode, caps.fixed_fan_speeds));
        if let Some(lock) = t.fan_lock {
            refs.fan_lock_label.set_text(names::fan_lock(lock));
            refs.fan_lock_row.set_visible(true);
        } else {
            refs.fan_lock_row.set_visible(false);
        }
        if let Some(ref sw) = refs.cool_boost_switch {
            let cb = t.cool_boost.or(profile.cool_boost).unwrap_or(false);
            sw.set_active(cb);
        }

        // Operating mode controls sync
        let rules = caps.mode_rules();
        let allowed_modes = mode_policy::allowed(&caps.operating_modes, t.power_limit, rules);
        let shown_mode = mode_policy::target(profile, &caps.operating_modes, t.power_limit, rules)
            .or(t.operating_mode);
        let note_key = match t.power_limit {
            PowerLimit::Battery => Some("OperatingMode_BatteryModeNote"),
            PowerLimit::LowBattery => Some("OperatingMode_LowBatteryNote"),
            PowerLimit::Adapter => Some("OperatingMode_AdapterNote"),
            PowerLimit::None => None,
        };
        for (mode, btn) in &refs.mode_buttons {
            let is_allowed = allowed_modes.contains(mode);
            btn.set_sensitive(is_allowed);
            btn.set_active(shown_mode == Some(*mode));
            if !is_allowed {
                btn.set_tooltip_text(note_key.map(l10n::get));
            } else {
                btn.set_tooltip_text(None);
            }
        }
        if let Some(mode) = shown_mode {
            refs.mode_desc.set_text(names::operating_mode_description(mode));
        }
        if let Some(key) = note_key {
            refs.mode_note.set_text(l10n::get(key));
            refs.mode_note.set_visible(true);
        } else {
            refs.mode_note.set_visible(false);
        }

        // Footer metadata: Power source & System temperature
        let power_text = if let Some(batt) = t.battery.and_then(|b| b.percent) {
            format!(
                "{} · {}",
                l10n::get(if t.on_ac_power {
                    "PowerSource_PluggedIn"
                } else {
                    "PowerSource_Battery"
                }),
                format::percent(Some(f64::from(batt)))
            )
        } else {
            l10n::get(if t.on_ac_power {
                "PowerSource_PluggedIn"
            } else {
                "PowerSource_Battery"
            })
            .to_owned()
        };
        refs.power_value.set_text(&power_text);

        if let (Some(lbl), Some(dot)) = (&refs.sys_temp_label, &refs.sys_dot) {
            lbl.set_text(&format::temperature(t.system_temperature, fahrenheit));
            update_temp_dot(dot, t.system_temperature);
        }

        self.syncing.set(false);
    }
}

fn build_temp_card(caption: &str) -> (gtk4::Box, gtk4::Label, gtk4::Box, gtk4::Label, SparklineChart) {
    let card = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(4)
        .build();
    card.add_css_class("card");
    card.add_css_class("metric-card");

    let hdr = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .build();
    let title = gtk4::Label::builder()
        .label(caption)
        .xalign(0.0)
        .hexpand(true)
        .build();
    title.add_css_class("dim-label");
    title.add_css_class("caption");
    let dot = gtk4::Box::builder().valign(gtk4::Align::Center).build();
    dot.add_css_class("temp-dot");
    dot.add_css_class("temp-unknown");
    hdr.append(&title);
    hdr.append(&dot);

    let value = gtk4::Label::builder().label("--").xalign(0.0).build();
    value.add_css_class("metric-value");
    value.add_css_class("numeric");

    let detail = gtk4::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    detail.add_css_class("dim-label");
    detail.add_css_class("caption");

    let spark = SparklineChart::new(SPARK_SAMPLES, 120);
    spark.widget().set_margin_top(10);

    card.append(&hdr);
    card.append(&value);
    card.append(&detail);
    card.append(spark.widget());

    (card, value, dot, detail, spark)
}

fn build_fan_card(caption: &str, gauge_size: i32, compact: bool, paused: bool) -> (gtk4::Box, FanRefs) {
    let card = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(if compact { 10 } else { 16 })
        .build();
    card.add_css_class("card");
    card.add_css_class("metric-card");
    card.add_css_class("fan-card");
    if compact {
        card.add_css_class("fan-card-compact");
    }

    let left = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(4)
        .hexpand(true)
        .valign(gtk4::Align::Center)
        .build();

    let title = gtk4::Label::builder()
        .label(caption)
        .xalign(0.0)
        .build();
    title.add_css_class("dim-label");
    title.add_css_class("caption");

    let rpm_row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .build();
    let rpm_label = gtk4::Label::builder()
        .label("--")
        .xalign(0.0)
        .valign(gtk4::Align::BaselineCenter)
        .build();
    rpm_label.add_css_class("metric-value");
    rpm_label.add_css_class("rpm-value");
    rpm_label.add_css_class("numeric");
    let unit_label = gtk4::Label::builder()
        .label(format::rpm_suffix())
        .xalign(0.0)
        .valign(gtk4::Align::BaselineCenter)
        .visible(false)
        .build();
    unit_label.add_css_class("metric-unit");
    unit_label.add_css_class("dim-label");
    rpm_row.append(&rpm_label);
    rpm_row.append(&unit_label);

    let behavior_label = gtk4::Label::builder()
        .label(l10n::get("FanBehavior_Auto"))
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .build();
    behavior_label.add_css_class("dim-label");
    behavior_label.add_css_class("caption");

    left.append(&title);
    left.append(&rpm_row);
    left.append(&behavior_label);

    let gauge = FanGauge::new(gauge_size);
    gauge.set_animations_paused(paused);

    card.append(&left);
    card.append(gauge.widget());

    (
        card,
        FanRefs {
            gauge,
            rpm_label,
            unit_label,
            behavior_label,
        },
    )
}

fn update_temp_dot(dot: &gtk4::Box, celsius: Option<f64>) {
    for cls in ["temp-cool", "temp-warm", "temp-hot", "temp-unknown"] {
        dot.remove_css_class(cls);
    }
    match celsius {
        Some(c) => dot.add_css_class(temperature_scale::css_class(c)),
        None => dot.add_css_class("temp-unknown"),
    }
}
