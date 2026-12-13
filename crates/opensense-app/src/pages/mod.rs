//! The pages under the navigation, drawn from the app's model.

pub mod dashboard;
pub mod fans;
pub mod lighting;
pub mod settings;
pub mod system;
pub mod transition;

use std::time::Instant;

use windows_reactor::*;

use crate::app::{Model, Msg, Page, PageTransition, SettingsMsg};
use crate::controls::info_bar::{self, InfoBarAction};
use crate::localization as l10n;
use crate::notices::Severity;
use crate::shell::window::{COMPACT_PANE_WIDTH, MainWindow, PANE_WIDTH};
use crate::theme::{self, Theme};

/// The selected page (plus the outgoing page while an atomic GPU transition runs), each in its own scroll view:
/// a column at most `PageMaxWidth` wide (padding included), centred.
pub fn view(
    model: &Model,
    theme: Theme,
    animator: &transition::PageAnimator,
    cx: &mut ViewContext<MainWindow>,
) -> View {
    let layers = match model.shell.page_transition {
        Some(PageTransition::Initial { page, started, .. }) => vec![keyed(
            page.tag(),
            page_layer(
                page,
                if started { 1.0 } else { 0.0 },
                started,
                model,
                theme,
                animator,
                cx,
            ),
        )],
        Some(PageTransition::Switch {
            from, to, started_at, ..
        }) => {
            let started = started_at.is_some();
            // Keep `from` at index 0 untouched in place while `to` pre-mounts at index 1 (`Border.opacity = 0.0`).
            // Once `started == true`, `to`'s GPU visual holds `Opacity = 0.0` until `t = 150 ms` on the exact same
            // Composition clock as `from`'s fade-out, so flipping `to`'s outer `Border` to `1.0` causes zero flash
            // and requires zero UI-thread work at the 150 ms seam.
            vec![
                keyed(from.tag(), page_layer(from, 1.0, false, model, theme, animator, cx)),
                keyed(
                    to.tag(),
                    page_layer(to, if started { 1.0 } else { 0.0 }, started, model, theme, animator, cx),
                ),
            ]
        }
        None => {
            let page = model.shell.page;
            vec![keyed(
                page.tag(),
                page_layer(page, 1.0, true, model, theme, animator, cx),
            )]
        }
    };
    Grid::new()
        .automation_id(transition::PAGE_HOST_ID)
        .keyed_children(layers)
        .into()
}

/// Whether `page` is currently visible on screen so its fan boost rings may ease smoothly.
/// Hidden, outgoing, and pre-mounting/delayed incoming layers snap directly to the current boost.
fn layer_animates_boost(model: &Model, page: Page, now: Instant) -> bool {
    if !model.animate() {
        return false;
    }
    match model.shell.page_transition {
        None => true,
        Some(PageTransition::Initial { started, .. }) => started,
        Some(PageTransition::Switch { to, started_at, .. }) => {
            page == to
                && started_at.is_some_and(|t0| now.saturating_duration_since(t0) >= transition::OUTGOING_FADE_DURATION)
        }
    }
}

fn page_layer(
    page: Page,
    opacity: f64,
    hit_test: bool,
    model: &Model,
    theme: Theme,
    animator: &transition::PageAnimator,
    cx: &mut ViewContext<MainWindow>,
) -> Border {
    let animate_boost = layer_animates_boost(model, page, Instant::now());
    let children = match page {
        Page::Dashboard => dashboard::view(model, theme, animate_boost, cx),
        Page::Fans => fans::view(model, theme, animate_boost, cx),
        Page::Lighting => lighting::view(model, theme, cx),
        Page::System => system::view(model, theme, cx),
        Page::Settings => settings::view(model, theme, cx),
    };
    // Use `ScrollViewer` (DirectManipulation -> `ninput.dll`), matching Windows Settings:
    // `CHAR_TRANSLATION_Y = (viewportHeight * 0.15) / 3.0` (15 % of viewport height per notch at the default 3 lines,
    // 250 ms cubic-bezier smooth scroll). WinUI 3's newer `ScrollView` routes mouse wheels through `dwmcorei.dll`,
    // where `CPointerDeviceCache::Query` only handles pointer digitizers and passes `0.0` for mice, leaving `ninput`
    // stuck at its 16 px/line (48 physical px/notch) fallback.
    let scroll = ScrollViewer::new()
        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
        .content(
            Border::new()
                .max_width(theme::PAGE_MAX_WIDTH)
                .padding(theme::page_padding())
                .content(StackPanel::new().spacing(16.0).children(children)),
        );
    // Outer `Border` hides `to` during pre-mount (`0.0 -> 1.0` once the GPU batch is armed) and controls hit-testing;
    // inner `Grid` owns the GPU Compositor `Opacity` and `Translation.Y` animations via `PageAnimator`.
    Border::new()
        .opacity(opacity)
        .is_hit_test_visible(hit_test)
        .on_pointer_pressed(crate::controls::fan_curve_editor::page_press_handler())
        .content(
            Grid::new()
                .automation_id(transition::page_layer_id(page))
                .element_ref(animator.host(page))
                .children((scroll,)),
        )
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

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::app::{Model, PageTransition};
    use crate::session::SessionState;
    use crate::startup::LaunchOptions;

    fn ready_model(animate: bool) -> Model {
        let mut model = Model::new_for_test(LaunchOptions::default());
        model.shell.state = SessionState::Ready;
        model.shell.fans_available = true;
        model.shell.lighting_available = true;
        model.window_visible = animate;
        model.animations = animate;
        model
    }

    #[test]
    fn gpu_page_transition_pre_mounts_starts_atomic_batch_and_finishes() {
        let mut model = ready_model(true);
        let t0 = Instant::now();
        model.navigate_at(Page::Settings, t0);
        assert_eq!(model.shell.page, Page::Settings);
        let Some(PageTransition::Switch {
            from,
            to,
            id,
            started_at,
        }) = model.shell.page_transition
        else {
            panic!("expected Switch transition, got {:?}", model.shell.page_transition);
        };
        assert_eq!(from, Page::Dashboard);
        assert_eq!(to, Page::Settings);
        assert!(started_at.is_none());

        // Stale IDs are ignored.
        model.start_page_transition_at(id + 99, t0);
        model.finish_page_transition_if(id + 99);
        assert_eq!(
            model.shell.page_transition,
            Some(PageTransition::Switch {
                from,
                to,
                id,
                started_at: None,
            })
        );

        // Layout completes -> atomic GPU batch starts.
        model.start_page_transition_at(id, t0);
        assert_eq!(
            model.shell.page_transition,
            Some(PageTransition::Switch {
                from,
                to,
                id,
                started_at: Some(t0),
            })
        );

        // Batch completes at 450 ms -> settles to None.
        model.finish_page_transition_if(id);
        assert!(model.shell.page_transition.is_none());
    }

    #[test]
    fn rapid_navigation_uses_currently_visible_page_as_outgoing_or_cancels() {
        let mut model = ready_model(true);
        let t0 = Instant::now();
        model.navigate_at(Page::Lighting, t0);
        let Some(PageTransition::Switch { id: id1, .. }) = model.shell.page_transition else {
            panic!("expected Switch");
        };
        model.start_page_transition_at(id1, t0);

        // Mid-fade (< 150 ms): Dashboard is still visible -> retargeting to Settings fades Dashboard -> Settings.
        model.navigate_at(Page::Settings, t0 + Duration::from_millis(50));
        let Some(PageTransition::Switch {
            from,
            to,
            id: id2,
            started_at,
        }) = model.shell.page_transition
        else {
            panic!("expected Switch");
        };
        assert_eq!(from, Page::Dashboard);
        assert_eq!(to, Page::Settings);
        assert_ne!(id2, id1);
        assert!(started_at.is_none());

        // Clicking back to Dashboard while Dashboard is still visible cancels cleanly.
        model.navigate_at(Page::Dashboard, t0 + Duration::from_millis(70));
        assert_eq!(model.shell.page, Page::Dashboard);
        assert!(model.shell.page_transition.is_none());

        // Mid-slide (>= 150 ms): Lighting is now visible -> navigating to Fans fades Lighting -> Fans.
        model.navigate_at(Page::Lighting, t0);
        let Some(PageTransition::Switch { id: id3, .. }) = model.shell.page_transition else {
            panic!("expected Switch");
        };
        model.start_page_transition_at(id3, t0);
        model.navigate_at(Page::Fans, t0 + Duration::from_millis(220));
        let Some(PageTransition::Switch { from, to, .. }) = model.shell.page_transition else {
            panic!("expected Switch");
        };
        assert_eq!(from, Page::Lighting);
        assert_eq!(to, Page::Fans);
    }

    #[test]
    fn animations_disabled_switches_page_immediately() {
        let mut model = ready_model(false);
        model.navigate(Page::System);
        assert_eq!(model.shell.page, Page::System);
        assert!(model.shell.page_transition.is_none());
    }

    #[test]
    fn layer_animates_boost_only_when_page_is_visible() {
        let mut model = ready_model(true);
        let t0 = Instant::now();

        // Settled active page: eases.
        assert!(layer_animates_boost(&model, Page::Dashboard, t0));

        // Window hidden: snaps.
        model.window_visible = false;
        assert!(!layer_animates_boost(&model, Page::Dashboard, t0));
        model.window_visible = true;

        // Pre-mounting incoming page (`started_at: None`): both outgoing and incoming snap.
        model.navigate_at(Page::Fans, t0);
        let Some(PageTransition::Switch { id, .. }) = model.shell.page_transition else {
            panic!("expected Switch");
        };
        assert!(!layer_animates_boost(&model, Page::Dashboard, t0));
        assert!(!layer_animates_boost(&model, Page::Fans, t0));

        // During the 150 ms outgoing fade: incoming page is still invisible on GPU -> snaps.
        model.start_page_transition_at(id, t0);
        let during_fade = t0 + Duration::from_millis(100);
        assert!(!layer_animates_boost(&model, Page::Dashboard, during_fade));
        assert!(!layer_animates_boost(&model, Page::Fans, during_fade));

        // Once the incoming page reveals (>= 150 ms): incoming eases, outgoing stays snapping.
        let after_reveal = t0 + transition::OUTGOING_FADE_DURATION;
        assert!(!layer_animates_boost(&model, Page::Dashboard, after_reveal));
        assert!(layer_animates_boost(&model, Page::Fans, after_reveal));
    }
}
