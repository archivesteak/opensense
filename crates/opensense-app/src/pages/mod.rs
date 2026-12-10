//! The pages under the navigation (C#'s Views), drawn from the app's model.

pub mod dashboard;
pub mod fans;
pub mod lighting;
pub mod settings;
pub mod system;

use windows_reactor::*;

use crate::app::{Model, Msg, Page, SettingsMsg};
use crate::controls::info_bar::{self, InfoBarAction};
use crate::localization as l10n;
use crate::notices::Severity;
use crate::shell::window::{COMPACT_PANE_WIDTH, MainWindow, PANE_WIDTH};
use crate::theme::{self, Theme};

/// The selected page, in a scroll view: a column at most PageMaxWidth wide (padding included), centred.
pub fn view(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let (key, children): (&str, Vec<View>) = match model.shell.page {
        Page::Dashboard => ("dashboard", dashboard::view(model, theme, cx)),
        Page::Fans => ("fans", fans::view(model, theme, cx)),
        Page::Lighting => ("lighting", lighting::view(model, theme, cx)),
        Page::System => ("system", system::view(model, theme, cx)),
        Page::Settings => ("settings", settings::view(model, theme, cx)),
    };
    // Keyed by page, so each page's controls (and scroll position) are its own.
    let page = ScrollView::new().content(
        Border::new()
            .max_width(theme::PAGE_MAX_WIDTH)
            .padding(theme::page_padding())
            .content(StackPanel::new().spacing(16.0).children(children)),
    );
    // A press no control took deselects the curve editors' points.
    let page = Border::new()
        .on_pointer_pressed(crate::controls::fan_curve_editor::page_press_handler())
        .content(page);
    Grid::new().keyed_children([keyed(key, page)]).into()
}

/// The update banner above every page, while an update found by the daily check waits (closing it means "later").
pub fn update_banner(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> Option<View> {
    let u = &model.updates;
    if !u.banner_open || u.available.is_none() {
        return None;
    }
    let message = |msg: SettingsMsg, cx: &mut ViewContext<MainWindow>| cx.message(Msg::Settings(msg));
    let hyperlink = |key: &str, on_click: Callback<()>| {
        HyperlinkButton::new()
            .content(TextBlock::new().text(l10n::get(key)))
            .on_click(on_click)
    };
    let mut content: Vec<View> = Vec::new();
    if u.is_downloading {
        content.push(ProgressBar::new().maximum(1.0).value(u.download_progress).into());
    }
    content.push(
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(4.0)
            .children((
                hyperlink("Update_WhatsNew/Content", message(SettingsMsg::WhatsNew, cx)),
                hyperlink("Update_Skip/Content", message(SettingsMsg::SkipUpdate, cx)).is_enabled(u.can_install()),
            ))
            .into(),
    );
    let content = StackPanel::new()
        .margin(Thickness::new(0.0, 0.0, 0.0, 12.0))
        .spacing(4.0)
        .children(content);
    let action = InfoBarAction::new(
        l10n::get("Update_Install/Content"),
        message(SettingsMsg::InstallUpdate, cx),
    )
    .accent()
    .enabled(u.can_install());
    let pane = if model.shell.pane_open {
        PANE_WIDTH
    } else {
        COMPACT_PANE_WIDTH
    };
    let bar = info_bar::view_with(
        theme,
        Severity::Informational,
        &u.banner_title(),
        &u.banner_message(),
        Some(action),
        Some(content.into()),
        Some(message(SettingsMsg::CloseBanner, cx)),
        model.window_width - pane - 72.0,
    );
    Some(
        Border::new()
            .margin(Thickness::new(0.0, 0.0, 0.0, 8.0))
            .content(bar)
            .into(),
    )
}
