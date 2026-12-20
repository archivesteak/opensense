//! Fans page: horizontal live fan cards with metallic FanGauge rotors, segmented Fan Mode selector,
//! GNOME-style PreferencesGroup (`boxed-list`) for Anti-throttle / CoolBoost / Fan table / DustDefender,
//! per-fan Custom controls (Fixed boost slider or upgraded FanCurveEditor), and safety preferences.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use opensense_contract::control::{FanControlMode, anti_throttle, fan_speed};
use opensense_contract::hardware::{FanBehavior, FanChip, FanId, FanTable};
use opensense_contract::monitoring::ThermalLimits;

use crate::format;
use crate::localization::{self as l10n, names};
use crate::pages::{Action, ActionFn, clear_box};
use crate::session::Session;
use crate::widgets::fan_curve_editor::FanCurveEditor;
use crate::widgets::fan_gauge::FanGauge;

const FAN_MODES: [FanControlMode; 3] = [FanControlMode::Auto, FanControlMode::Max, FanControlMode::Custom];

struct FanTileRefs {
    gauge: FanGauge,
    rpm_label: gtk4::Label,
    unit_label: gtk4::Label,
    behavior_label: gtk4::Label,
}

struct ManualFanRefs {
    chip: FanChip,
    card: gtk4::Box,
    editor: Option<FanCurveEditor>,
    scale: Option<gtk4::Scale>,
    pct_label: Option<gtk4::Label>,
}

struct LiveRefs {
    lock_banner: adw::Banner,
    mode_group: gtk4::Box,
    mode_buttons: Vec<(FanControlMode, gtk4::ToggleButton)>,
    mode_desc: gtk4::Label,
    auto_boost_row: Option<adw::SwitchRow>,
    cool_boost_row: Option<adw::SwitchRow>,
    fan_table_row: Option<adw::ComboRow>,
    dust_row: Option<(adw::ActionRow, gtk4::Spinner, gtk4::Button)>,
    fans: BTreeMap<FanId, FanTileRefs>,
    manual: BTreeMap<FanId, ManualFanRefs>,
    restore_row: adw::SwitchRow,
}

pub struct FansPage {
    scroll: gtk4::ScrolledWindow,
    content: gtk4::Box,
    live: RefCell<Option<LiveRefs>>,
    syncing: Rc<Cell<bool>>,
    animations_paused: Cell<bool>,
    on_action: ActionFn,
}

impl FansPage {
    pub fn new(on_action: ActionFn) -> Self {
        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(12)
            .build();
        content.add_css_class("page-scroll-content");

        let clamp = adw::Clamp::builder()
            .maximum_size(1040)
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

    pub fn rebuild(&self, session: &Session, fahrenheit: bool, dust_refusal: Option<&str>) {
        clear_box(&self.content);
        let caps = session.capabilities();
        let profile = &session.settings().profile;
        let latest = session.latest.as_ref();
        let limits = latest.map(|t| t.limits).unwrap_or(ThermalLimits::DEFAULT);
        let controllable = caps.controllable_fans();
        let locked = latest.and_then(|t| t.fan_lock);
        let paused = self.animations_paused.get();

        let lock_banner = adw::Banner::builder()
            .revealed(locked.is_some())
            .title(locked.map(names::fan_lock).unwrap_or(""))
            .build();
        self.content.append(&lock_banner);

        // Top live horizontal fan cards (3-up for triple-fan laptops so the curve editor stays above the fold)
        let mut fans = BTreeMap::new();
        if !caps.fans.is_empty() {
            let cols = if caps.fans.len() == 3 { 3 } else { 2 };
            let compact = cols == 3;
            let gauge_size = if compact { 84 } else { 108 };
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
                fans.insert(fan.id, frefs);
            }
            self.content.append(&fans_grid);
        }

        // Mode selector card
        let mode_card = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(10)
            .build();
        mode_card.add_css_class("card");
        mode_card.add_css_class("section-card");

        let linked = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .homogeneous(true)
            .sensitive(!controllable.is_empty() && locked.is_none())
            .build();
        linked.add_css_class("linked");

        let mut mode_buttons = Vec::new();
        let mut head: Option<gtk4::ToggleButton> = None;
        for fm in FAN_MODES {
            let btn = gtk4::ToggleButton::builder()
                .label(names::fan_mode(fm))
                .active(profile.mode == fm)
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
                    act(Action::SetFanMode(fm));
                }
            });
            linked.append(&btn);
            mode_buttons.push((fm, btn));
        }

        let mode_desc = gtk4::Label::builder()
            .label(names::fan_mode_description(profile.mode, caps.fixed_fan_speeds))
            .xalign(0.0)
            .wrap(true)
            .build();
        mode_desc.add_css_class("dim-label");
        mode_desc.add_css_class("caption");
        mode_card.append(&linked);
        mode_card.append(&mode_desc);
        self.content.append(&mode_card);

        // Custom per-fan cards (Fixed boost slider or upgraded FanCurveEditor)
        let mut manual = BTreeMap::new();
        if profile.mode == FanControlMode::Custom && !controllable.is_empty() {
            for fan in &controllable {
                let setting = profile.manual_for(fan.id);
                let curve = profile.curve_for(fan.id).curve;
                let overlay = anti_throttle::for_chip(fan.chip, limits);

                let card = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Vertical)
                    .spacing(12)
                    .sensitive(locked.is_none())
                    .build();
                card.add_css_class("card");
                card.add_css_class("section-card");

                // Card header: Fan name, Reset button (curve mode), Fixed/Curve segmented switcher
                let hdr = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .spacing(10)
                    .build();
                let name_lbl = gtk4::Label::builder()
                    .label(names::fan(fan.id, &caps.fans))
                    .xalign(0.0)
                    .hexpand(true)
                    .build();
                name_lbl.add_css_class("title-4");
                hdr.append(&name_lbl);

                if setting.use_curve {
                    let preset_btn = gtk4::Button::builder()
                        .label(format!(
                            "{}: {}",
                            l10n::get("Fans_Presets/Content"),
                            l10n::get("Fans_PresetDefault/Text")
                        ))
                        .build();
                    let act = Rc::clone(&self.on_action);
                    let fid = fan.id;
                    preset_btn.connect_clicked(move |_| act(Action::ResetFanCurveDefault(fid)));
                    hdr.append(&preset_btn);
                }

                let kind_box = gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .build();
                kind_box.add_css_class("linked");
                let fixed_btn = gtk4::ToggleButton::builder()
                    .label(l10n::get("Fans_BoostFixed/Content"))
                    .active(!setting.use_curve)
                    .build();
                let curve_btn = gtk4::ToggleButton::builder()
                    .label(l10n::get("Fans_BoostCurve/Content"))
                    .active(setting.use_curve)
                    .group(&fixed_btn)
                    .build();
                {
                    let sync = Rc::clone(&self.syncing);
                    let act = Rc::clone(&self.on_action);
                    let fid = fan.id;
                    fixed_btn.connect_toggled(move |b| {
                        if !sync.get() && b.is_active() {
                            act(Action::SetFanUseCurve(fid, false));
                        }
                    });
                }
                {
                    let sync = Rc::clone(&self.syncing);
                    let act = Rc::clone(&self.on_action);
                    let fid = fan.id;
                    curve_btn.connect_toggled(move |b| {
                        if !sync.get() && b.is_active() {
                            act(Action::SetFanUseCurve(fid, true));
                        }
                    });
                }
                kind_box.append(&fixed_btn);
                kind_box.append(&curve_btn);
                hdr.append(&kind_box);
                card.append(&hdr);

                if setting.use_curve {
                    let act = Rc::clone(&self.on_action);
                    let fid = fan.id;
                    let editor = FanCurveEditor::new(curve, Some(overlay), fahrenheit, move |new_curve| {
                        act(Action::SetFanCurve(fid, new_curve));
                    });
                    card.append(editor.widget());
                    let help = gtk4::Label::builder()
                        .label(l10n::get("Fans_CurveHelp/Text"))
                        .xalign(0.0)
                        .wrap(true)
                        .build();
                    help.add_css_class("dim-label");
                    help.add_css_class("caption");
                    card.append(&help);
                    manual.insert(
                        fan.id,
                        ManualFanRefs {
                            chip: fan.chip,
                            card,
                            editor: Some(editor),
                            scale: None,
                            pct_label: None,
                        },
                    );
                } else {
                    let min_pct = if caps.fixed_fan_speeds {
                        f64::from(caps.minimum_fixed_fan_speed.max(0))
                    } else {
                        0.0
                    };
                    let top_row = gtk4::Box::builder()
                        .orientation(gtk4::Orientation::Horizontal)
                        .spacing(12)
                        .build();
                    let slider_title = gtk4::Label::builder()
                        .label(l10n::get(if caps.fixed_fan_speeds {
                            "Fans_SpeedFixed"
                        } else {
                            "Fans_Boost/Header"
                        }))
                        .xalign(0.0)
                        .hexpand(true)
                        .build();
                    let pct_label = gtk4::Label::builder()
                        .label(format::percent(Some(f64::from(setting.percent))))
                        .build();
                    pct_label.add_css_class("title-2");
                    pct_label.add_css_class("numeric");
                    top_row.append(&slider_title);
                    top_row.append(&pct_label);

                    let adj = gtk4::Adjustment::new(
                        f64::from(setting.percent).max(min_pct),
                        min_pct,
                        100.0,
                        f64::from(fan_speed::STEP),
                        f64::from(fan_speed::STEP) * 2.0,
                        0.0,
                    );
                    let scale = gtk4::Scale::builder()
                        .orientation(gtk4::Orientation::Horizontal)
                        .adjustment(&adj)
                        .draw_value(false)
                        .hexpand(true)
                        .build();
                    for mark in (0..=100).step_by(fan_speed::STEP as usize) {
                        if f64::from(mark) >= min_pct {
                            scale.add_mark(f64::from(mark), gtk4::PositionType::Bottom, None);
                        }
                    }

                    let sync = Rc::clone(&self.syncing);
                    let act = Rc::clone(&self.on_action);
                    let lbl_ref = pct_label.clone();
                    let fid = fan.id;
                    scale.connect_value_changed(move |sc| {
                        let snapped = fan_speed::nearest(sc.value().round() as i32);
                        lbl_ref.set_text(&format::percent(Some(f64::from(snapped))));
                        if !sync.get() {
                            act(Action::SetFanPercent(fid, snapped));
                        }
                    });

                    card.append(&top_row);
                    card.append(&scale);
                    manual.insert(
                        fan.id,
                        ManualFanRefs {
                            chip: fan.chip,
                            card,
                            editor: None,
                            scale: Some(scale),
                            pct_label: Some(pct_label),
                        },
                    );
                }

                self.content.append(&manual[&fan.id].card);
            }
        }

        // Authentic libadwaita PreferencesGroup (`boxed-list`) for fan options + safety
        let group = adw::PreferencesGroup::new();
        let mut auto_boost_row = None;
        let mut cool_boost_row = None;
        let mut fan_table_row = None;
        let mut dust_row = None;

        if profile.mode == FanControlMode::Auto {
            let row = adw::SwitchRow::builder()
                .title(l10n::get("Fans_AutoBoost/Header"))
                .subtitle(l10n::get(if caps.fixed_fan_speeds {
                    "Fans_AutoBoostFixed"
                } else {
                    "Fans_AutoBoost/Description"
                }))
                .active(profile.auto_boost)
                .build();
            let sync = Rc::clone(&self.syncing);
            let act = Rc::clone(&self.on_action);
            row.connect_active_notify(move |r| {
                if !sync.get() {
                    act(Action::SetAutoBoost(r.is_active()));
                }
            });
            group.add(&row);
            auto_boost_row = Some(row);
        }

        if caps.cool_boost && profile.mode != FanControlMode::Max {
            let cb = profile
                .cool_boost
                .or_else(|| session.firmware().and_then(|f| f.cool_boost))
                .unwrap_or(false);
            let row = adw::SwitchRow::builder()
                .title("CoolBoost")
                .subtitle(l10n::get(if caps.fixed_fan_speeds {
                    "Fans_CoolBoostFixed"
                } else {
                    "Fans_CoolBoost/Description"
                }))
                .active(cb)
                .build();
            let sync = Rc::clone(&self.syncing);
            let act = Rc::clone(&self.on_action);
            row.connect_active_notify(move |r| {
                if !sync.get() {
                    act(Action::SetCoolBoost(r.is_active()));
                }
            });
            group.add(&row);
            cool_boost_row = Some(row);
        }

        if caps.fan_table && profile.mode != FanControlMode::Max {
            let model = gtk4::StringList::new(&[
                l10n::get("Fans_FanTableStandard/Content"),
                l10n::get("Fans_FanTableFaster/Content"),
                l10n::get("Fans_FanTableFastest/Content"),
            ]);
            let tbl = profile
                .fan_table
                .or_else(|| session.firmware().and_then(|f| f.fan_table))
                .unwrap_or(FanTable::Standard);
            let idx = (tbl as u32).saturating_sub(1);
            let row = adw::ComboRow::builder()
                .title(l10n::get("Fans_FanTable/Header"))
                .subtitle(l10n::get("Fans_FanTable/Description"))
                .model(&model)
                .selected(idx)
                .build();
            let sync = Rc::clone(&self.syncing);
            let act = Rc::clone(&self.on_action);
            row.connect_selected_notify(move |r| {
                if !sync.get()
                    && let Some(t) = FanTable::from_number(i64::from(r.selected()) + 1)
                {
                    act(Action::SetFanTable(t));
                }
            });
            group.add(&row);
            fan_table_row = Some(row);
        }

        if caps.dust_defender {
            let running = latest.and_then(|t| t.dust_defender_running) == Some(true);
            let subtitle = if running {
                l10n::get("DustDefender_Running").to_owned()
            } else {
                dust_refusal
                    .map(str::to_owned)
                    .unwrap_or_else(|| l10n::get("DustDefender_Description").to_owned())
            };
            let row = adw::ActionRow::builder()
                .title("DustDefender")
                .subtitle(subtitle)
                .build();
            let spinner = gtk4::Spinner::builder()
                .spinning(running)
                .visible(running)
                .valign(gtk4::Align::Center)
                .build();
            let btn = gtk4::Button::builder()
                .label(l10n::get("Fans_CleanNow/Content"))
                .sensitive(!running)
                .valign(gtk4::Align::Center)
                .build();
            btn.add_css_class("pill");
            let act = Rc::clone(&self.on_action);
            btn.connect_clicked(move |_| act(Action::StartDustDefender));
            row.add_suffix(&spinner);
            row.add_suffix(&btn);
            group.add(&row);
            dust_row = Some((row, spinner, btn));
        }

        let restore_row = adw::SwitchRow::builder()
            .title(l10n::get("Fans_HandBack/Header"))
            .subtitle(l10n::get("Fans_HandBack/Description"))
            .active(profile.safety.restore_auto_on_exit)
            .build();
        {
            let sync = Rc::clone(&self.syncing);
            let act = Rc::clone(&self.on_action);
            restore_row.connect_active_notify(move |r| {
                if !sync.get() {
                    act(Action::SetRestoreAutoOnExit(r.is_active()));
                }
            });
        }
        group.add(&restore_row);
        self.content.append(&group);

        *self.live.borrow_mut() = Some(LiveRefs {
            lock_banner,
            mode_group: linked,
            mode_buttons,
            mode_desc,
            auto_boost_row,
            cool_boost_row,
            fan_table_row,
            dust_row,
            fans,
            manual,
            restore_row,
        });

        self.update_telemetry(session, fahrenheit, dust_refusal);
    }

    pub fn update_telemetry(&self, session: &Session, fahrenheit: bool, dust_refusal: Option<&str>) {
        let borrow = self.live.borrow();
        let Some(refs) = borrow.as_ref() else {
            return;
        };
        let caps = session.capabilities();
        let profile = &session.settings().profile;
        let Some(t) = session.latest.as_ref() else {
            return;
        };

        self.syncing.set(true);

        let unlocked = t.fan_lock.is_none();
        refs.mode_group.set_sensitive(!caps.controllable_fans().is_empty() && unlocked);
        if let Some(lock) = t.fan_lock {
            refs.lock_banner.set_title(names::fan_lock(lock));
            refs.lock_banner.set_revealed(true);
        } else {
            refs.lock_banner.set_revealed(false);
        }

        for (fm, btn) in &refs.mode_buttons {
            btn.set_active(profile.mode == *fm);
        }
        refs.mode_desc
            .set_text(names::fan_mode_description(profile.mode, caps.fixed_fan_speeds));

        if let Some(ref row) = refs.auto_boost_row {
            row.set_active(profile.auto_boost);
        }
        if let Some(ref row) = refs.cool_boost_row {
            row.set_active(t.cool_boost.or(profile.cool_boost).unwrap_or(false));
        }
        if let Some(ref row) = refs.fan_table_row {
            let tbl = profile
                .fan_table
                .or_else(|| session.firmware().and_then(|f| f.fan_table))
                .unwrap_or(FanTable::Standard);
            row.set_selected((tbl as u32).saturating_sub(1));
        }
        if let Some((row, spinner, btn)) = &refs.dust_row {
            let running = t.dust_defender_running == Some(true);
            spinner.set_spinning(running);
            spinner.set_visible(running);
            btn.set_sensitive(!running);
            if running {
                row.set_subtitle(l10n::get("DustDefender_Running"));
            } else {
                row.set_subtitle(dust_refusal.unwrap_or_else(|| l10n::get("DustDefender_Description")));
            }
        }

        for fan in &t.fans {
            if let Some(fref) = refs.fans.get(&fan.id) {
                fref.gauge.update(fan.rpm, fan.boost_percent);
                fref.rpm_label.set_text(&format::rpm_number(fan.rpm));
                fref.unit_label.set_visible(fan.rpm.is_some());
                fref.behavior_label
                    .set_text(&names::fan_behavior(fan.behavior, fan.boost_percent));
            }
        }

        for (&fid, mref) in &refs.manual {
            mref.card.set_sensitive(unlocked);
            if let Some(ref editor) = mref.editor {
                let temp = if mref.chip == FanChip::Gpu {
                    t.gpu_temperature
                        .or(if t.gpu_asleep { None } else { t.cpu_temperature })
                } else {
                    t.cpu_temperature
                };
                let pct = match t.fan(fid) {
                    Some(f) if f.behavior == FanBehavior::Max => Some(100.0),
                    Some(f) => f.boost_percent.map(f64::from),
                    None => None,
                };
                editor.set_anti_throttle(Some(anti_throttle::for_chip(mref.chip, t.limits)));
                editor.set_live(temp, pct, fahrenheit);
                editor.set_curve(&profile.curve_for(fid).curve);
            }
            if let (Some(scale), Some(lbl)) = (&mref.scale, &mref.pct_label) {
                let pct = profile.manual_for(fid).percent;
                scale.set_value(f64::from(pct));
                lbl.set_text(&format::percent(Some(f64::from(pct))));
            }
        }

        refs.restore_row.set_active(profile.safety.restore_auto_on_exit);
        self.syncing.set(false);
    }
}

fn build_fan_card(caption: &str, gauge_size: i32, compact: bool, paused: bool) -> (gtk4::Box, FanTileRefs) {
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
        FanTileRefs {
            gauge,
            rpm_label,
            unit_label,
            behavior_label,
        },
    )
}
