//! Native `adw::AlertDialog` prompts and confirmations.

use std::sync::Arc;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use opensense_contract::bios;
use opensense_contract::hardware::GpuMode;

use crate::localization as l10n;

fn basic_confirm(
    parent: &impl IsA<gtk4::Widget>,
    title: &str,
    body: &str,
    confirm_label: &str,
    destructive: bool,
    on_done: impl FnOnce(bool) + 'static,
) {
    let dialog = adw::AlertDialog::new(Some(title), Some(body));
    dialog.add_response("cancel", l10n::get("GpuSwitch_Cancel"));
    dialog.add_response("confirm", confirm_label);
    dialog.set_response_appearance(
        "confirm",
        if destructive {
            adw::ResponseAppearance::Destructive
        } else {
            adw::ResponseAppearance::Suggested
        },
    );
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.choose(parent, None::<&gtk4::gio::Cancellable>, move |resp| {
        on_done(resp == "confirm");
    });
}

pub fn confirm_gpu_mode(parent: &impl IsA<gtk4::Widget>, mode: GpuMode, on_done: impl FnOnce(bool) + 'static) {
    let (title, body) = match mode {
        GpuMode::Discrete => ("GpuSwitch_DiscreteTitle", "GpuSwitch_DiscreteMessage"),
        GpuMode::Automatic => ("GpuSwitch_AutomaticTitle", "GpuSwitch_AutomaticMessage"),
        GpuMode::Hybrid => ("GpuSwitch_HybridTitle", "GpuSwitch_HybridMessage"),
    };
    basic_confirm(
        parent,
        l10n::get(title),
        l10n::get(body),
        l10n::get("GpuSwitch_RestartLater"),
        false,
        on_done,
    );
}

pub fn confirm_calibration(parent: &impl IsA<gtk4::Widget>, on_done: impl FnOnce(bool) + 'static) {
    basic_confirm(
        parent,
        l10n::get("Calibration_Confirm_Title"),
        l10n::get("Calibration_Confirm_Message"),
        l10n::get("Calibration_Confirm_Start"),
        false,
        on_done,
    );
}

pub fn confirm_overclock(parent: &impl IsA<gtk4::Widget>, on_done: impl FnOnce(bool) + 'static) {
    basic_confirm(
        parent,
        l10n::get("GpuClocks_Confirm_Title"),
        l10n::get("GpuClocks_Confirm_Message"),
        l10n::get("GpuClocks_Confirm_Overclock"),
        true,
        on_done,
    );
}

pub fn confirm_dangerous_bios_first(parent: &impl IsA<gtk4::Widget>, on_done: impl FnOnce(bool) + 'static) {
    basic_confirm(
        parent,
        l10n::get("BiosDangerousEnable_Title"),
        l10n::get("BiosDangerousEnable_Message"),
        l10n::get("BiosDangerousEnable_Continue"),
        true,
        on_done,
    );
}

pub fn confirm_dangerous_bios_second(parent: &impl IsA<gtk4::Widget>, on_done: impl FnOnce(bool) + 'static) {
    basic_confirm(
        parent,
        l10n::get("BiosDangerousSure_Title"),
        l10n::get("BiosDangerousSure_Message"),
        l10n::get("BiosDangerousSure_Enable"),
        true,
        on_done,
    );
}

pub fn confirm_dangerous_bios_setting(
    parent: &impl IsA<gtk4::Widget>,
    name: &str,
    value: &str,
    on_done: impl FnOnce(bool) + 'static,
) {
    basic_confirm(
        parent,
        l10n::get("BiosDanger_Title"),
        &l10n::format("BiosDanger_Message", &[&name, &value]),
        l10n::get("BiosDanger_Change"),
        true,
        on_done,
    );
}

pub fn confirm_bios_defaults(parent: &impl IsA<gtk4::Widget>, user: bool, on_done: impl FnOnce(bool) + 'static) {
    let (title, body) = if user {
        ("BiosUserDefaults_Title", "BiosUserDefaults_Message")
    } else {
        ("BiosDefaults_Title", "BiosDefaults_Message")
    };
    basic_confirm(
        parent,
        l10n::get(title),
        l10n::get(body),
        l10n::get("BiosDefaults_Load"),
        true,
        on_done,
    );
}

pub fn confirm_bios_password_save(
    parent: &impl IsA<gtk4::Widget>,
    setting: &str,
    on_done: impl FnOnce(bool) + 'static,
) {
    basic_confirm(
        parent,
        l10n::get("BiosPasswordSave_Title"),
        &l10n::format("BiosPasswordSave_Message", &[&setting]),
        l10n::get("BiosPasswordSave_Save"),
        true,
        on_done,
    );
}

pub fn prompt_bios_password(
    parent: &impl IsA<gtk4::Widget>,
    wrong: bool,
    on_done: impl FnOnce(Option<String>) + 'static,
) {
    let body = l10n::get(if wrong {
        "BiosPassword_Wrong"
    } else {
        "BiosPassword_Message"
    });
    let dialog = adw::AlertDialog::new(Some(l10n::get("BiosPassword_Title")), Some(body));
    let entry = gtk4::PasswordEntry::builder()
        .show_peek_icon(true)
        .activates_default(true)
        .build();
    dialog.set_extra_child(Some(&entry));
    dialog.add_response("cancel", l10n::get("GpuSwitch_Cancel"));
    dialog.add_response("ok", l10n::get("BiosPassword_Continue"));
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    dialog.set_response_enabled("ok", false);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");

    let d_ref = dialog.clone();
    entry.connect_changed(move |e| {
        d_ref.set_response_enabled("ok", !e.text().is_empty());
    });

    let entry_read = entry.clone();
    dialog.choose(parent, None::<&gtk4::gio::Cancellable>, move |resp| {
        if resp == "ok" {
            on_done(Some(entry_read.text().to_string()));
        } else {
            on_done(None);
        }
    });
}

pub fn prompt_new_bios_password(
    parent: &impl IsA<gtk4::Widget>,
    setting: &str,
    max_length: usize,
    on_done: impl FnOnce(Option<String>) + 'static,
) {
    let dialog = adw::AlertDialog::new(
        Some(l10n::get("BiosNewPassword_Title")),
        Some(&l10n::format("BiosNewPassword_Message", &[&setting])),
    );
    let box_v = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(8)
        .build();
    let first = gtk4::PasswordEntry::builder()
        .placeholder_text(l10n::get("BiosNewPassword_First"))
        .show_peek_icon(true)
        .build();
    let second = gtk4::PasswordEntry::builder()
        .placeholder_text(l10n::get("BiosNewPassword_Again"))
        .show_peek_icon(true)
        .activates_default(true)
        .build();
    box_v.append(&first);
    box_v.append(&second);
    dialog.set_extra_child(Some(&box_v));
    dialog.add_response("cancel", l10n::get("GpuSwitch_Cancel"));
    dialog.add_response("ok", l10n::get("BiosNewPassword_Set"));
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    dialog.set_response_enabled("ok", false);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");

    let update_valid = {
        let d = dialog.clone();
        let f = first.clone();
        let s = second.clone();
        move || {
            let t1 = f.text();
            let t2 = s.text();
            let ok = t1 == t2 && t1.chars().count() <= max_length && bios::is_plain_text(&t1, false);
            d.set_response_enabled("ok", ok);
        }
    };
    {
        let u = update_valid.clone();
        first.connect_changed(move |_| u());
    }
    second.connect_changed(move |_| update_valid());

    let f_read = first.clone();
    dialog.choose(parent, None::<&gtk4::gio::Cancellable>, move |resp| {
        if resp == "ok" {
            on_done(Some(f_read.text().to_string()));
        } else {
            on_done(None);
        }
    });
}

pub fn confirm_boot_logo(
    parent: &impl IsA<gtk4::Widget>,
    bytes: Arc<[u8]>,
    turn_on_animation: bool,
    on_done: impl FnOnce(bool) + 'static,
) {
    let body = l10n::get(if turn_on_animation {
        "BootLogo_Confirm_MessageWithAnimation"
    } else {
        "BootLogo_Confirm_Message"
    });
    let dialog = adw::AlertDialog::new(Some(l10n::get("BootLogo_Confirm_Title")), Some(body));
    if let Ok(tex) = gdk::Texture::from_bytes(&glib::Bytes::from(&bytes[..])) {
        let pic = gtk4::Picture::for_paintable(&tex);
        pic.set_content_fit(gtk4::ContentFit::Contain);
        pic.set_size_request(240, 140);
        dialog.set_extra_child(Some(&pic));
    }
    dialog.add_response("cancel", l10n::get("GpuSwitch_Cancel"));
    dialog.add_response("confirm", l10n::get("BootLogo_Confirm_Use"));
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("confirm"));
    dialog.set_close_response("cancel");
    dialog.choose(parent, None::<&gtk4::gio::Cancellable>, move |resp| {
        on_done(resp == "confirm");
    });
}
