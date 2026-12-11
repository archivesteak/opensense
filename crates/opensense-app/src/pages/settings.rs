//! The Settings page (C#'s SettingsPage.xaml): starting with Windows and opening the window, appearance, the laptop and
//! what OpenSense may change on it, updates, troubleshooting and about.

use std::cell::RefCell;

use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_reactor::*;

use crate::app::{Model, Msg, SettingsMsg};
use crate::controls::info_bar::{self, InfoBarAction};
use crate::controls::settings_card::{ContentAlignment, SettingsCard};
use crate::controls::settings_expander::SettingsExpander;
use crate::localization as l10n;
use crate::notices::Severity;
use crate::services::open_shortcut;
use crate::shell::window::{LOGO, MainWindow};
use crate::theme::{self, Theme};
use crate::viewmodels::settings::SettingsViewModel;
use crate::viewmodels::updates::UpdateViewModel;

/// Segoe Fluent Icons' KeyboardStandard with the sparkle, cut the way Windows' own sparkle glyphs are and, like
/// SquareSparkle, narrowed so the small star sits on its edge (made by make-keyboard-sparkle.py). A 20 px em like the
/// other header icons; [`NITROSENSE_KEY_MARGIN`] makes up the em box below the keyboard.
const NITROSENSE_KEY_ICON: &str = "M2.45,16.25 L15.05,16.25 Q15.54,16.25 15.98,16.05 Q16.43,15.85 16.76,15.51 Q17.01,15.27 17.18,14.97 Q17.03,15 16.88,15 Q16.49,15 16.15,14.83 Q16,14.76 15.87,14.65 Q15.7,14.81 15.49,14.9 Q15.26,15 15,15 L2.5,15 Q2.24,15 2.01,14.9 Q1.78,14.8 1.61,14.64 Q1.45,14.47 1.35,14.24 Q1.25,14.01 1.25,13.75 L1.25,5 Q1.25,4.74 1.35,4.51 Q1.45,4.29 1.62,4.12 Q1.79,3.95 2.01,3.85 Q2.24,3.75 2.5,3.75 L7.61,3.75 Q7.69,3.54 7.83,3.35 Q8.14,2.91 8.64,2.72 Q8.94,2.59 9.25,2.5 L2.45,2.5 Q1.96,2.5 1.52,2.7 Q1.07,2.9 0.74,3.24 Q0.4,3.57 0.2,4.02 Q0,4.46 0,4.95 L0,13.8 Q0,14.29 0.2,14.73 Q0.4,15.18 0.74,15.51 Q1.07,15.85 1.52,16.05 Q1.96,16.25 2.45,16.25 Z M13.12,12.5 L4.38,12.5 Q4.12,12.5 3.94,12.69 Q3.75,12.87 3.75,13.12 Q3.75,13.38 3.94,13.56 Q4.12,13.75 4.38,13.75 L13.12,13.75 Q13.38,13.75 13.56,13.56 Q13.75,13.38 13.75,13.12 Q13.75,12.87 13.56,12.69 Q13.38,12.5 13.12,12.5 Z M16.89,7.5 Q17.15,7.5 17.25,7.75 Q17.34,7.99 17.41,8.24 Q17.48,8.49 17.57,8.73 Q17.71,9.15 17.95,9.4 Q18.19,9.65 18.46,9.8 Q18.73,9.95 19,10.03 Q19.28,10.12 19.5,10.19 Q19.72,10.25 19.86,10.35 Q20,10.45 20,10.62 Q20,10.87 19.75,10.98 Q19.52,11.07 19.27,11.14 Q19.02,11.21 18.79,11.29 Q18.38,11.43 18.12,11.66 Q17.87,11.89 17.72,12.17 Q17.57,12.44 17.49,12.72 Q17.4,13.01 17.32,13.23 Q17.25,13.46 17.15,13.6 Q17.05,13.75 16.88,13.75 Q16.69,13.75 16.59,13.61 Q16.49,13.47 16.43,13.25 Q16.36,13.03 16.28,12.75 Q16.2,12.47 16.05,12.2 Q15.9,11.92 15.64,11.68 Q15.38,11.45 14.96,11.3 Q14.73,11.22 14.48,11.15 Q14.24,11.07 14,10.99 Q13.9,10.94 13.82,10.84 Q13.75,10.75 13.75,10.62 Q13.75,10.38 14,10.27 Q14.24,10.18 14.49,10.11 Q14.74,10.04 14.98,9.96 Q15.39,9.82 15.64,9.59 Q15.89,9.37 16.04,9.07 Q16.2,8.78 16.3,8.44 Q16.41,8.11 16.53,7.75 Q16.58,7.64 16.68,7.57 Q16.78,7.5 16.89,7.5 Z M5.62,10.31 Q5.62,9.92 5.9,9.65 Q6.17,9.38 6.56,9.38 Q6.95,9.38 7.23,9.65 Q7.5,9.92 7.5,10.31 Q7.5,10.7 7.23,10.98 Q6.95,11.25 6.56,11.25 Q6.17,11.25 5.9,10.98 Q5.62,10.7 5.62,10.31 Z M9.65,9.65 Q9.38,9.92 9.38,10.31 Q9.38,10.7 9.65,10.98 Q9.92,11.25 10.31,11.25 Q10.7,11.25 10.98,10.98 Q11.25,10.7 11.25,10.31 Q11.25,9.92 10.98,9.65 Q10.7,9.38 10.31,9.38 Q9.92,9.38 9.65,9.65 Z M8.85,4.07 Q8.75,4.21 8.75,4.38 Q8.75,4.74 9.1,4.87 Q9.42,5.01 9.77,5.11 Q10.11,5.21 10.44,5.31 Q11.03,5.52 11.38,5.85 Q11.74,6.18 11.95,6.56 Q12.17,6.94 12.28,7.33 Q12.39,7.72 12.5,8.04 Q12.6,8.35 12.73,8.55 Q12.87,8.75 13.12,8.75 Q13.3,8.75 13.43,8.66 Q13.55,8.56 13.62,8.4 Q13.75,8.08 13.85,7.73 Q13.95,7.39 14.06,7.06 Q14.51,5.76 15.81,5.31 Q16.14,5.2 16.48,5.1 Q16.82,5 17.15,4.87 Q17.31,4.81 17.41,4.68 Q17.5,4.55 17.5,4.38 Q17.5,4.2 17.41,4.07 Q17.31,3.95 17.15,3.88 Q16.83,3.75 16.48,3.65 Q16.14,3.55 15.81,3.44 Q15.21,3.22 14.76,2.78 Q14.31,2.33 14.09,1.73 Q13.97,1.39 13.88,1.04 Q13.78,0.69 13.65,0.35 Q13.59,0.2 13.46,0.1 Q13.32,0 13.15,0 Q12.99,0 12.85,0.09 Q12.71,0.19 12.65,0.35 L12.63,0.41 L12.6,0.54 L12.58,0.6 Q12.43,1.06 12.28,1.5 Q12.13,1.94 11.9,2.31 Q11.67,2.68 11.33,2.97 Q10.99,3.26 10.47,3.44 Q10.13,3.55 9.78,3.65 Q9.43,3.74 9.1,3.88 Q8.95,3.94 8.85,4.07 Z M3.12,6.56 Q3.12,6.17 3.4,5.9 Q3.67,5.62 4.06,5.62 Q4.45,5.62 4.73,5.9 Q5,6.17 5,6.56 Q5,6.95 4.73,7.23 Q4.45,7.5 4.06,7.5 Q3.67,7.5 3.4,7.23 Q3.12,6.95 3.12,6.56 Z M7.15,5.9 Q6.88,6.17 6.88,6.56 Q6.88,6.95 7.15,7.23 Q7.42,7.5 7.81,7.5 Q8.2,7.5 8.48,7.23 Q8.75,6.95 8.75,6.56 Q8.75,6.17 8.48,5.9 Q8.2,5.62 7.81,5.62 Q7.42,5.62 7.15,5.9 Z";
const NITROSENSE_KEY_MARGIN: Thickness = Thickness {
    left: 0.0,
    top: 0.0,
    right: 0.0,
    bottom: 3.75,
};

pub const PAWN_IO: &str = "https://pawnio.eu/";

pub fn view(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> Vec<View> {
    let width = model.page_width();
    let mut column: Vec<View> = vec![theme::page_title(l10n::get("Settings_Title/Text")).into()];
    startup(model, theme, width, cx, &mut column);
    appearance(model, theme, width, cx, &mut column);
    laptop(model, theme, width, cx, &mut column);
    updates(model, theme, width, cx, &mut column);
    troubleshooting(model, theme, width, cx, &mut column);
    about(model, theme, width, &mut column);

    // Recording takes keys at the page, before any control reacts to them (Tab, Space, arrows).
    let recording = model.settings.recording_shortcut;
    let page = Border::new()
        .on_preview_key_down(RoutedCallback::new(move |info: KeyEventInfo| {
            if !recording {
                return false;
            }
            // The physical key state: the modifiers as held now.
            let down = |key: i32| unsafe { GetAsyncKeyState(key) } as u16 & 0x8000 != 0;
            let msg = SettingsMsg::ShortcutKey(info.key, down(0x11), down(0x12), down(0x10), down(0x5B) || down(0x5C));
            crate::app::send(Msg::Settings(msg));
            true
        }))
        .content(StackPanel::new().spacing(4.0).children(column));
    vec![page.into()]
}

fn header(key: &str) -> View {
    theme::section_header(l10n::get(key)).into()
}

fn message(msg: SettingsMsg, cx: &mut ViewContext<MainWindow>) -> Callback<()> {
    cx.message(Msg::Settings(msg))
}

/// A card with the header and, where there is one, the description its key has.
fn card(glyph: &str, key: &str) -> SettingsCard {
    SettingsCard::new(glyph, l10n::get(&format!("{key}/Header"))).description(l10n::get(&format!("{key}/Description")))
}

fn switch_card(glyph: &str, key: &str, is_on: bool, theme: Theme, width: f64, toggled: Callback<bool>) -> View {
    card(glyph, key)
        .content(theme::toggle(is_on).on_toggled(toggled))
        .view(theme, width)
}

fn button(text: impl AsRef<str>, on_click: Callback<()>) -> Button {
    Button::new()
        .content(TextBlock::new().text(text.as_ref()))
        .on_click(on_click)
}

fn hyperlink(key: &str, on_click: Callback<()>) -> HyperlinkButton {
    HyperlinkButton::new()
        .content(TextBlock::new().text(l10n::get(key)))
        .on_click(on_click)
}

/// Secondary text the user can select and copy (the serial number, the version).
fn selectable(text: &str, theme: Theme) -> TextBlock {
    TextBlock::new()
        .text(text)
        .foreground(theme.text_secondary())
        .is_text_selection_enabled(true)
}

fn startup(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>, column: &mut Vec<View>) {
    let vm = &model.settings;
    let ui = &model.user.current().ui;
    column.push(header("Settings_Startup/Text"));
    let toggled = crate::app::sync_callback(cx, |on: bool| Msg::Settings(SettingsMsg::StartWithWindows(on)));
    column.push(switch_card(
        "\u{E7E8}",
        "Settings_StartWithWindows",
        vm.start_with_windows,
        theme,
        width,
        toggled,
    ));

    let icon = PathIcon::new().data(NITROSENSE_KEY_ICON).margin(NITROSENSE_KEY_MARGIN);
    let toggled = crate::app::sync_callback(cx, |on: bool| Msg::Settings(SettingsMsg::NitroSenseKey(on)));
    column.push(
        SettingsCard::with_icon(icon, l10n::get("Settings_NitroSenseKey/Header"))
            .description(l10n::get("Settings_NitroSenseKey/Description"))
            .content(theme::toggle(ui.open_with_nitro_sense_key).on_toggled(toggled))
            .view(theme, width),
    );

    // Click, then press the key or combination; Esc cancels.
    let text = if vm.recording_shortcut {
        l10n::get("Settings_ShortcutRecording").to_owned()
    } else if let Some(shortcut) = &ui.open_shortcut {
        open_shortcut::describe(shortcut)
    } else {
        l10n::get("Settings_ShortcutNone").to_owned()
    };
    let record = Border::new()
        .on_lost_focus(cx.callback(|_: FocusEventInfo| Msg::Settings(SettingsMsg::CancelShortcut)))
        .content(button(text, message(SettingsMsg::RecordShortcut, cx)).min_width(140.0));
    let mut buttons: Vec<View> = vec![record.into()];
    if ui.open_shortcut.is_some() {
        let clear = Button::new()
            .content(FontIcon::new().glyph("\u{E711}").font_size(12.0))
            .on_click(message(SettingsMsg::ClearShortcut, cx))
            .tooltip(l10n::get(
                "Settings_ShortcutClear/[using:Microsoft.UI.Xaml.Controls]ToolTipService.ToolTip",
            ));
        buttons.push(clear);
    }
    let help = if vm.shortcut_taken {
        "Settings_ShortcutTaken"
    } else {
        "Settings_ShortcutHelp"
    };
    column.push(
        SettingsCard::new("\u{EDA7}", l10n::get("Settings_OpenShortcut/Header"))
            .description(l10n::get(help))
            .content(
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children(buttons),
            )
            .view(theme, width),
    );

    let toggled = crate::app::sync_callback(cx, |on: bool| Msg::Settings(SettingsMsg::CloseToTray(on)));
    column.push(switch_card(
        "\u{E89F}",
        "Settings_CloseToTray",
        ui.close_to_tray,
        theme,
        width,
        toggled,
    ));
}

fn appearance(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>, column: &mut Vec<View>) {
    let vm = &model.settings;
    let ui = &model.user.current().ui;
    column.push(header("Settings_Appearance/Text"));
    // Each name is in its own language; WinUI's ComboBox draws them in the app's.
    let languages = ComboBox::new()
        .items_source(SettingsViewModel::languages())
        .selected_index(Some(vm.language_index))
        .min_width(200.0)
        .on_selection_changed(crate::app::sync_callback(cx, |index: Option<usize>| {
            Msg::Settings(SettingsMsg::Language(index))
        }));
    column.push(
        card("\u{F2B7}", "Settings_Language")
            .content(languages)
            .view(theme, width),
    );
    // Closed, WinUI's InfoBar still took its place in the column's spacing.
    column.push(if vm.language_restart_needed {
        let action = InfoBarAction::new(
            l10n::get("Settings_LanguageRestartNow/Content"),
            message(SettingsMsg::Restart, cx),
        );
        info_bar::view(
            theme,
            Severity::Informational,
            l10n::get("Settings_LanguageRestart/Title"),
            l10n::get("Settings_LanguageRestart/Message"),
            Some(action),
            width,
        )
    } else {
        Border::new().into()
    });

    let themes = ComboBox::new()
        .items_source(SettingsViewModel::theme_names())
        .selected_index(usize::try_from(ui.theme).ok())
        .min_width(200.0)
        .on_selection_changed(crate::app::sync_callback(cx, |index: Option<usize>| {
            Msg::Settings(SettingsMsg::Theme(index))
        }));
    column.push(card("\u{E790}", "Settings_Theme").content(themes).view(theme, width));
    let toggled = crate::app::sync_callback(cx, |on: bool| Msg::Settings(SettingsMsg::Fahrenheit(on)));
    column.push(switch_card(
        "\u{E9CA}",
        "Settings_Fahrenheit",
        ui.use_fahrenheit,
        theme,
        width,
        toggled,
    ));
}

fn laptop(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>, column: &mut Vec<View>) {
    let vm = &model.settings;
    column.push(header("Settings_Laptop/Text"));
    // Opens to the serial number and SNID, named as on the label and in Acer Care Center.
    let item_width = SettingsExpander::item_width(width);
    let mut items = Vec::new();
    if !vm.serial_number.is_empty() {
        let row = SettingsCard::plain("SN").content(selectable(&vm.serial_number, theme));
        items.push(KeyedView::new("sn", row.item_view(theme, item_width)));
    }
    if !vm.snid.is_empty() {
        let row = SettingsCard::plain("SNID").content(selectable(&vm.snid, theme));
        items.push(KeyedView::new("snid", row.item_view(theme, item_width)));
    }
    let header = SettingsCard::new("\u{E7F8}", &vm.laptop_model).description(&vm.bios_version);
    column.push(SettingsExpander::new(header).items(items).view(theme, width));

    let mut sensors =
        SettingsCard::new("\u{E9CA}", l10n::get("Settings_Sensors/Header")).description(&vm.temperature_sources);
    if vm.pawn_io_missing {
        sensors = sensors.content(hyperlink(
            "Settings_GetPawnIO/Content",
            message(SettingsMsg::GetPawnIo, cx),
        ));
    }
    column.push(sensors.view(theme, width));

    if vm.operating_modes_switch_available {
        let toggled = crate::app::sync_callback(cx, |on: bool| Msg::Settings(SettingsMsg::OperatingModes(on)));
        column.push(
            SettingsCard::new("\u{E7BA}", l10n::get("Settings_OperatingModes/Header"))
                .description(&vm.operating_modes_description)
                .content(theme::toggle(vm.operating_modes_on).on_toggled(toggled))
                .view(theme, width),
        );
    }
    if vm.mag_key_switch_available {
        let toggled = crate::app::sync_callback(cx, |on: bool| Msg::Settings(SettingsMsg::MagKey(on)));
        column.push(switch_card(
            "\u{E765}",
            "Settings_MagKey",
            vm.mag_key_on,
            theme,
            width,
            toggled,
        ));
    }
    // For the BIOS of the 2025 Predators on: its settings on the System page, then the dangerous ones.
    if vm.bios_settings_available {
        let toggled = crate::app::sync_callback(cx, |on: bool| Msg::Settings(SettingsMsg::BiosSettings(on)));
        column.push(switch_card(
            "\u{E713}",
            "Settings_BiosSettings",
            vm.bios_settings_on,
            theme,
            width,
            toggled,
        ));
    }
    if vm.dangerous_bios_settings_available() {
        let toggled = crate::app::sync_callback(cx, |on: bool| Msg::Settings(SettingsMsg::DangerousBios(on)));
        column.push(switch_card(
            "\u{E7BA}",
            "Settings_DangerousBiosSettings",
            vm.dangerous_bios_settings_on,
            theme,
            width,
            toggled,
        ));
    }
}

fn updates(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>, column: &mut Vec<View>) {
    let u = &model.updates;
    column.push(header("Settings_Updates/Text"));
    // The version and "Check now"; with an update found it opens downward to offer it.
    let check = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children((
            ProgressRing::new().width(20.0).height(20.0).is_active(u.is_checking),
            button(
                l10n::get("Settings_CheckNow/Content"),
                message(SettingsMsg::CheckNow, cx),
            )
            .is_enabled(u.can_check()),
        ));
    let card = SettingsCard::new("\u{E895}", UpdateViewModel::current_version_text())
        .description(&u.status)
        .content(check);
    if u.available.is_none() {
        column.push(card.view(theme, width));
    } else {
        let item_width = SettingsExpander::item_width(width);
        let actions = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .children((
                hyperlink("Update_WhatsNew/Content", message(SettingsMsg::WhatsNew, cx)),
                hyperlink("Update_Skip/Content", message(SettingsMsg::SkipUpdate, cx)).is_enabled(u.can_install()),
                button(
                    l10n::get("Update_Install/Content"),
                    message(SettingsMsg::InstallUpdate, cx),
                )
                .style(ButtonStyle::Accent)
                .is_enabled(u.can_install()),
            ));
        let offer = SettingsCard::plain(u.banner_title())
            .description(u.banner_message())
            .content(actions);
        let mut items = vec![KeyedView::new("offer", offer.item_view(theme, item_width))];
        if u.is_downloading {
            let progress = SettingsCard::plain("")
                .content_alignment(ContentAlignment::Vertical)
                .content(ProgressBar::new().maximum(1.0).value(u.download_progress));
            items.push(KeyedView::new("progress", progress.item_view(theme, item_width)));
        }
        let changed = crate::app::sync_callback(cx, |open: bool| Msg::Settings(SettingsMsg::UpdateExpanded(open)));
        column.push(
            SettingsExpander::new(card)
                .expanded(u.details_open, changed)
                .items(items)
                .view(theme, width),
        );
    }
    let toggled = crate::app::sync_callback(cx, |on: bool| Msg::Settings(SettingsMsg::AutoUpdate(on)));
    let on = model.user.current().updates.check_automatically;
    column.push(switch_card(
        "\u{E823}",
        "Settings_AutoUpdate",
        on,
        theme,
        width,
        toggled,
    ));
}

fn troubleshooting(model: &Model, theme: Theme, width: f64, cx: &mut ViewContext<MainWindow>, column: &mut Vec<View>) {
    let vm = &model.settings;
    column.push(header("Settings_Troubleshooting/Text"));
    let copy = if vm.copied.is_some() {
        l10n::get("Settings_Copied")
    } else {
        l10n::get("Settings_Copy/Content")
    };
    let mut buttons: Vec<View> = vec![button(copy, message(SettingsMsg::CopyDiagnostics, cx)).into()];
    if vm.has_service_logs {
        buttons.push(
            button(
                l10n::get("Settings_ServiceLogs/Content"),
                message(SettingsMsg::ServiceLogs, cx),
            )
            .into(),
        );
    }
    buttons.push(button(l10n::get("Settings_AppLogs/Content"), message(SettingsMsg::AppLogs, cx)).into());
    let buttons = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children(buttons);
    column.push(
        card("\u{E9D9}", "Settings_Diagnostics")
            .content(buttons)
            .view(theme, width),
    );
}

fn about(model: &Model, theme: Theme, width: f64, column: &mut Vec<View>) {
    let vm = &model.settings;
    column.push(header("Settings_About/Text"));
    let item_width = SettingsExpander::item_width(width);
    let row = |text: &str| {
        SettingsCard::plain("")
            .content_alignment(ContentAlignment::Left)
            .content(
                TextBlock::new()
                    .text(text)
                    .foreground(theme.text_secondary())
                    .text_wrapping(TextWrapping::Wrap),
            )
            .item_view(theme, item_width)
    };
    let items = vec![
        KeyedView::new("mode", row(&vm.mode_description)),
        KeyedView::new("trademarks", row(l10n::get("Settings_Trademarks/Text"))),
    ];
    let icon = Image::new().width(20.0).height(20.0).source_data(logo_icon(model.hwnd));
    let version = l10n::format("Settings_Version", &[&SettingsViewModel::version()]);
    let header = SettingsCard::with_icon(icon, "OpenSense")
        .description(l10n::get("Settings_AboutOpenSense/Description"))
        .content(selectable(&version, theme));
    column.push(SettingsExpander::new(header).items(items).view(theme, width));
}

/// The logo as the C# app's BitmapIcon drew it: scaled to the 20 px icon's size in pixels once per display scale.
fn logo_icon(hwnd: Option<isize>) -> EncodedImage {
    thread_local! {
        static SCALED: RefCell<Option<(u32, EncodedImage)>> = const { RefCell::new(None) };
    }
    let pixels = (20.0 * crate::platform::window_scale(hwnd)).round() as u32;
    SCALED.with(|scaled| {
        let mut scaled = scaled.borrow_mut();
        if let Some((size, image)) = scaled.as_ref()
            && *size == pixels
        {
            return image.clone();
        }
        // Windows' imaging waits on its own threads; not on the UI thread's.
        let png = std::thread::spawn(move || crate::pictures::scaled_png(LOGO, pixels))
            .join()
            .ok()
            .flatten();
        let image = png.map_or_else(|| EncodedImage::from_static(LOGO), EncodedImage::new);
        *scaled = Some((pixels, image.clone()));
        image
    })
}
