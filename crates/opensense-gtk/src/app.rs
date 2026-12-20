//! GTK4 / libadwaita application lifecycle, CLI parsing (`--socket`, `--minimized`, `--smoke-test`,
//! `--screenshot-dir`, `--theme`), minimal layout CSS, fallback font setup, RTL setup,
//! and single-window activation.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::pango::prelude::FontFamilyExt as _;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::localization as l10n;
use crate::window::{LaunchOptions, WindowController, load_user_settings};

pub const APP_ID: &str = "io.github.archivesteak.OpenSense";

pub fn run() -> glib::ExitCode {
    let opts = Rc::new(parse_args());
    let (store, user_settings) = load_user_settings();
    let tag = l10n::apply(user_settings.ui.language.as_deref());
    log::info!("OpenSense GTK starting (locale: {tag})");

    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::default())
        .build();

    let controller: Rc<RefCell<Option<Rc<WindowController>>>> = Rc::new(RefCell::new(None));
    let opts_activate = Rc::clone(&opts);
    let store_cell = Rc::new(RefCell::new(Some((store, user_settings))));

    app.connect_startup(|_| {
        configure_typography();
        load_css();
        if l10n::is_right_to_left() {
            gtk4::Widget::set_default_direction(gtk4::TextDirection::Rtl);
        }
    });

    app.connect_activate(move |app| {
        if let Some(existing) = controller.borrow().as_ref() {
            existing.present();
            return;
        }
        let (store, user) = store_cell
            .borrow_mut()
            .take()
            .unwrap_or_else(load_user_settings);
        let built = WindowController::build(app, store, user, &opts_activate);
        *controller.borrow_mut() = Some(built);
    });

    // Pass empty argv so GTK does not reject custom flags like --socket / --smoke-test.
    app.run_with_args::<&str>(&[])
}

fn load_css() {
    let style_provider = gtk4::CssProvider::new();
    style_provider.load_from_string(include_str!("style.css"));

    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &style_provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

fn configure_typography() {
    let Some(settings) = gtk4::Settings::default() else {
        return;
    };

    let current = settings.gtk_font_name().unwrap_or_default();
    let is_legacy_default = current.is_empty()
        || current.starts_with("Sans")
        || current.starts_with("DejaVu");

    if is_legacy_default {
        settings.set_gtk_xft_antialias(1);
        settings.set_gtk_xft_hinting(1);
        settings.set_gtk_xft_hintstyle(Some("hintslight"));
        settings.set_gtk_xft_rgba(Some("rgb"));

        let probe = gtk4::Label::new(None);
        let families: Vec<String> = probe
            .pango_context()
            .list_families()
            .into_iter()
            .map(|f| f.name().to_string())
            .collect();
        const PREFERRED: &[(&str, &str)] = &[
            ("Adwaita Sans", "Adwaita Sans 11"),
            ("Cantarell", "Cantarell 11"),
            ("Inter", "Inter 10.5"),
        ];
        if let Some((_, spec)) = PREFERRED
            .iter()
            .find(|(family, _)| families.iter().any(|installed| installed.eq_ignore_ascii_case(family)))
        {
            settings.set_gtk_font_name(Some(spec));
            log::info!("OpenSense GTK using fallback UI font: {spec}");
        }
    }
}

fn parse_args() -> LaunchOptions {
    let mut socket_override = std::env::var_os("OPENSENSE_SOCKET")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let mut minimized = false;
    let mut smoke_test = false;
    let mut screenshot_dir = None;
    let mut theme_override = None;

    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--minimized" {
            minimized = true;
        } else if arg == "--smoke-test" {
            smoke_test = true;
        } else if arg == "--socket" {
            if let Some(val) = args.next() {
                socket_override = Some(PathBuf::from(val));
            }
        } else if arg == "--screenshot-dir" {
            if let Some(val) = args.next() {
                screenshot_dir = Some(PathBuf::from(val));
            }
        } else if arg == "--theme" {
            if let Some(val) = args.next()
                && let Some(s) = val.to_str()
            {
                theme_override = parse_theme(s);
            }
        } else if let Some(s) = arg.to_str() {
            if let Some(val) = s.strip_prefix("--socket=") {
                socket_override = Some(PathBuf::from(val));
            } else if let Some(val) = s.strip_prefix("--screenshot-dir=") {
                screenshot_dir = Some(PathBuf::from(val));
            } else if let Some(val) = s.strip_prefix("--theme=") {
                theme_override = parse_theme(val);
            }
        }
    }

    if screenshot_dir.is_some() && theme_override.is_none() {
        theme_override = Some(1);
    }

    LaunchOptions {
        socket_override,
        minimized,
        smoke_test,
        screenshot_dir,
        theme_override,
    }
}

fn parse_theme(value: &str) -> Option<i32> {
    match value.trim().to_ascii_lowercase().as_str() {
        "system" | "default" | "0" => Some(0),
        "light" | "1" => Some(1),
        "dark" | "2" => Some(2),
        _ => {
            log::warn!("Ignoring unknown --theme value: {value}");
            None
        }
    }
}
