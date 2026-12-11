//! Native WinUI GPU Compositor page transitions matching C#'s `Frame` + `EntranceNavigationTransitionInfo`:
//!
//! 1. **Pre-mount**: the incoming page mounts invisibly (`Border.opacity = 0.0`, hit-testing disabled) alongside
//!    the outgoing page so XAML constructs and lays out all controls *before* the transition starts.
//! 2. **Single atomic GPU batch (`450 ms` total, `0 ms` blank gap)**: once the incoming page reports non-zero
//!    layout bounds (`CompositionHostEvent::Metrics`) and both `ElementCompositionPreview` visuals are resolved,
//!    ONE `CompositionScopedBatch` commits all three GPU animations onto the same DWM/Composition clock:
//!    - Outgoing `Opacity`: `this.StartingValue -> 0.0` over `150 ms` (`cubic-bezier(0.8, 0.0, 1.0, 0.5)`).
//!    - Incoming `Opacity`: held at `0.0` during the `150 ms` delay (`SetInitialValueBeforeDelay`), then snaps
//!      instantly to `1.0` on the exact frame the outgoing page finishes fading out.
//!    - Incoming `Translation.Y`: held at `+150.0` DIPs during the `150 ms` delay, then glides `+150.0 -> 0.0`
//!      over `300 ms` (`cubic-bezier(0.1, 0.9, 0.2, 1.0)`).
//! 3. **Zero mid-transition UI work**: no `CompositionTarget::Rendering` ticks, no per-frame `MainWindow::view()`
//!    rebuilds, and no XAML tree teardown at the `150 ms` seam — `from` unmounts only after `CompositionScopedBatch`
//!    fires `Completed` at `450 ms`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use windows_core::{EventRevoker, HSTRING, IUnknown, Interface};
use windows_numerics::Vector2;
use windows_reactor::{CompositionHostEvent, ElementObservation, ElementRef, Grid, LocalSender};

use crate::app::{Msg, Page, PageTransition};
use crate::winui::UiThread;
use crate::winui::bindings::{
    AnimationDelayBehavior, CompositionBatchTypes, Compositor, ElementCompositionPreview, ScalarKeyFrameAnimation,
    Visual,
};

/// `AutomationProperties.AutomationId` on the outer `Grid` holding mounted page layers.
pub const PAGE_HOST_ID: &str = "opensense-page-host";

/// Duration of the outgoing page fade-out in WinUI's `EntranceNavigationTransitionInfo` (Page Refresh).
pub const OUTGOING_FADE_DURATION: Duration = Duration::from_millis(150);
/// Duration of the incoming page slide-up in WinUI's `EntranceNavigationTransitionInfo`.
pub const INCOMING_SLIDE_DURATION: Duration = Duration::from_millis(300);
/// Starting vertical offset (DIPs) of the incoming page in WinUI's `EntranceNavigationTransitionInfo`.
pub const INCOMING_OFFSET_Y: f32 = 150.0;

/// Win32 fallback timer ID on the UI thread mailbox in case a Composition batch never completes (e.g. minimized).
const TIMER_TRANSITION_FALLBACK: usize = 4;
const FALLBACK_TIMEOUT: Duration = Duration::from_millis(850);

const OPACITY_PROPERTY: &str = "Opacity";
const TRANSLATION_Y_PROPERTY: &str = "Translation.Y";

pub fn page_layer_id(page: Page) -> &'static str {
    match page {
        Page::Dashboard => "opensense-page-dashboard",
        Page::Fans => "opensense-page-fans",
        Page::Lighting => "opensense-page-lighting",
        Page::System => "opensense-page-system",
        Page::Settings => "opensense-page-settings",
    }
}

/// Owns the 5 page composition host references and drives GPU Compositor animations for page transitions.
pub struct PageAnimator {
    slots: [PageSlot; Page::COUNT],
    shared: Rc<RefCell<AnimatorState>>,
}

struct PageSlot {
    host: ElementRef<Grid>,
    _observation: ElementObservation,
}

#[derive(Default)]
struct SlotVisual {
    mounted: bool,
    laid_out: bool,
    compositor: Option<Compositor>,
    visual: Option<Visual>,
}

struct AnimatorState {
    slots: [SlotVisual; Page::COUNT],
    transition: Option<PageTransition>,
    /// Transition id whose atomic GPU batch has already been committed.
    started_id: Option<u64>,
    /// Active `CompositionScopedBatch::Completed` revoker.
    batch: Option<EventRevoker>,
    /// MainWindow's local sender, refreshed on each `view()` pass.
    sender: Option<LocalSender<Msg>>,
}

impl PageAnimator {
    pub fn new() -> Self {
        let shared = Rc::new(RefCell::new(AnimatorState {
            slots: std::array::from_fn(|_| SlotVisual::default()),
            transition: None,
            started_id: None,
            batch: None,
            sender: None,
        }));
        let slots = std::array::from_fn(|index| {
            let page = Page::ALL[index];
            let host = ElementRef::<Grid>::new();
            let state_for_cb = Rc::clone(&shared);
            let observation = host.observe_composition_host(move |event| match event {
                CompositionHostEvent::Ready {
                    compositor,
                    width,
                    height,
                    ..
                } => {
                    on_host_ready(page, &state_for_cb, compositor, width, height);
                }
                CompositionHostEvent::Metrics { width, height, .. } => {
                    on_host_metrics(page, &state_for_cb, width, height);
                }
            });
            PageSlot {
                host,
                _observation: observation,
            }
        });
        Self { slots, shared }
    }

    pub fn host(&self, page: Page) -> &ElementRef<Grid> {
        &self.slots[page.index()].host
    }

    /// Synchronizes the GPU compositor slots with the latest [`Model::shell`](crate::app::Shell) transition state.
    /// Called once per `MainWindow::view()` pass (not per animation frame).
    pub fn sync(&self, ready: bool, active_page: Page, transition: Option<PageTransition>, sender: LocalSender<Msg>) {
        let mut state = self.shared.borrow_mut();
        state.sender = Some(sender);

        let mut mounted = [false; Page::COUNT];
        if ready {
            match transition {
                Some(PageTransition::Initial { page, .. }) => {
                    mounted[page.index()] = true;
                }
                Some(PageTransition::Switch { from, to, .. }) => {
                    mounted[from.index()] = true;
                    mounted[to.index()] = true;
                }
                None => {
                    mounted[active_page.index()] = true;
                }
            }
        }
        for (i, slot) in state.slots.iter_mut().enumerate() {
            if !mounted[i] {
                slot.mounted = false;
                slot.laid_out = false;
                slot.compositor = None;
                slot.visual = None;
            } else {
                slot.mounted = true;
            }
        }

        let prev = state.transition;
        let effective = if ready { transition } else { None };
        state.transition = effective;

        if effective.is_none() && prev.is_some() {
            state.batch = None;
            state.started_id = None;
            if ready {
                let slot = &state.slots[active_page.index()];
                if let (Some(compositor), Some(visual)) = (&slot.compositor, &slot.visual) {
                    snap_visual_to_rest(compositor, visual);
                }
            }
            return;
        }

        drop(state);
        try_advance(&self.shared);
    }
}

fn on_host_ready(
    page: Page,
    shared: &Rc<RefCell<AnimatorState>>,
    compositor_unknown: IUnknown,
    width: f64,
    height: f64,
) {
    let Ok(compositor) = compositor_unknown.cast::<Compositor>() else {
        return;
    };
    let visual = resolve_page_visual(page);
    {
        let mut state = shared.borrow_mut();
        let slot = &mut state.slots[page.index()];
        if !slot.mounted {
            return;
        }
        slot.compositor = Some(compositor);
        if width > 0.0 && height > 0.0 {
            slot.laid_out = true;
        }
        if visual.is_some() {
            slot.visual = visual;
        }
    }
    try_advance(shared);
}

fn on_host_metrics(page: Page, shared: &Rc<RefCell<AnimatorState>>, width: f64, height: f64) {
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let needs_visual = {
        let state = shared.borrow();
        let slot = &state.slots[page.index()];
        slot.mounted && slot.visual.is_none()
    };
    let visual = if needs_visual { resolve_page_visual(page) } else { None };

    let changed = {
        let mut state = shared.borrow_mut();
        let slot = &mut state.slots[page.index()];
        if !slot.mounted {
            return;
        }
        let prev_laid_out = slot.laid_out;
        let prev_has_visual = slot.visual.is_some();
        slot.laid_out = true;
        if visual.is_some() {
            slot.visual = visual;
        }
        !prev_laid_out || (!prev_has_visual && slot.visual.is_some())
    };
    if changed {
        try_advance(shared);
    }
}

/// Resolves the page layer's native WinUI Composition `Visual` via `ElementCompositionPreview` and enables
/// Composition `Translation` on it so `Translation.Y` animates purely on the GPU without fighting XAML layout.
fn resolve_page_visual(page: Page) -> Option<Visual> {
    let element = crate::winui::find_page_element(PAGE_HOST_ID, page_layer_id(page))?;
    if let Err(error) = ElementCompositionPreview::SetIsTranslationEnabled(&element, true) {
        log::warn!("SetIsTranslationEnabled failed for {}: {error}", page.tag());
        return None;
    }
    match ElementCompositionPreview::GetElementVisual(&element) {
        Ok(visual) => Some(visual),
        Err(error) => {
            log::warn!("GetElementVisual failed for {}: {error}", page.tag());
            None
        }
    }
}

/// Starts the atomic GPU Compositor batch once the incoming page is ready and laid out.
fn try_advance(shared: &Rc<RefCell<AnimatorState>>) {
    let mut state = shared.borrow_mut();
    match state.transition {
        Some(PageTransition::Initial { page, id, .. }) => {
            if state.started_id == Some(id) {
                return;
            }
            let slot = &state.slots[page.index()];
            let sender = state.sender.clone();
            let (Some(compositor), Some(visual)) = (slot.compositor.clone(), slot.visual.clone()) else {
                arm_fallback_finish(id, sender);
                return;
            };
            if !slot.laid_out {
                arm_fallback_finish(id, sender);
                return;
            }
            state.started_id = Some(id);
            state.batch = None;
            drop(state);

            if start_initial_gpu(&compositor, &visual, shared, id) {
                dispatch_sync(Msg::PageTransitionStart(id), sender);
            } else {
                dispatch_sync(Msg::PageTransitionFinish(id), sender);
            }
        }
        Some(PageTransition::Switch { from, to, id, .. }) => {
            if state.started_id == Some(id) {
                return;
            }
            let from_slot = &state.slots[from.index()];
            let to_slot = &state.slots[to.index()];
            let sender = state.sender.clone();
            let (Some(compositor), Some(from_visual), Some(to_visual)) = (
                from_slot.compositor.clone(),
                from_slot.visual.clone(),
                to_slot.visual.clone(),
            ) else {
                arm_fallback_finish(id, sender);
                return;
            };
            // Wait until `to` has finished XAML layout while invisible so the entire 450 ms GPU batch
            // (150 ms fade-out -> 0 ms seam -> 300 ms slide-up) executes with zero UI-thread stalls.
            if !to_slot.laid_out {
                arm_fallback_finish(id, sender);
                return;
            }
            state.started_id = Some(id);
            state.batch = None;
            drop(state);

            if start_switch_gpu(&compositor, &from_visual, &to_visual, shared, id) {
                dispatch_sync(Msg::PageTransitionStart(id), sender);
            } else {
                dispatch_sync(Msg::PageTransitionFinish(id), sender);
            }
        }
        None => {}
    }
}

/// Starts the initial-load 300 ms Fluent-decelerate GPU slide-up (`150 -> 0` DIPs).
fn start_initial_gpu(compositor: &Compositor, visual: &Visual, shared: &Rc<RefCell<AnimatorState>>, id: u64) -> bool {
    let run = || -> windows_core::Result<EventRevoker> {
        let slide = create_slide_animation(compositor, Duration::ZERO)?;
        let batch = compositor.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        visual.StartAnimation(&HSTRING::from(TRANSLATION_Y_PROPERTY), &slide)?;
        batch.End()?;
        attach_finish_listener(batch, shared, id)
    };
    finish_batch_setup(run(), shared, id, "initial slide-in")
}

/// Starts BOTH phases of `EntranceNavigationTransitionInfo` on ONE GPU Compositor clock:
/// - `from`: `Opacity` `StartingValue -> 0.0` over `150 ms` (`cubic-bezier(0.8, 0.0, 1.0, 0.5)`)
/// - `to`: `Opacity` held `0.0` for `150 ms`, then snaps to `1.0` at `t = 150 ms` (0 ms blank gap!)
/// - `to`: `Translation.Y` held `+150.0` for `150 ms`, then `+150.0 -> 0.0` over `300 ms` (`cubic-bezier(0.1, 0.9, 0.2, 1.0)`)
fn start_switch_gpu(
    compositor: &Compositor,
    from_visual: &Visual,
    to_visual: &Visual,
    shared: &Rc<RefCell<AnimatorState>>,
    id: u64,
) -> bool {
    let run = || -> windows_core::Result<EventRevoker> {
        // Outgoing 150 ms ease-in fade-out.
        let fade_ease =
            compositor.CreateCubicBezierEasingFunction(Vector2 { x: 0.8, y: 0.0 }, Vector2 { x: 1.0, y: 0.5 })?;
        let fade_out = compositor.CreateScalarKeyFrameAnimation()?;
        fade_out.InsertExpressionKeyFrame(0.0, &HSTRING::from("this.StartingValue"))?;
        fade_out.InsertKeyFrameWithEasingFunction(1.0, 0.0, &fade_ease)?;
        fade_out.SetDuration(time_span(OUTGOING_FADE_DURATION))?;

        // Incoming visibility gate: holds `0.0` for the exact 150 ms fade-out duration on the GPU clock,
        // then snaps to full `1.0` on the very first frame of the slide-up (0 ms blank gap!).
        let reveal = compositor.CreateScalarKeyFrameAnimation()?;
        reveal.InsertKeyFrame(0.0, 0.0)?;
        reveal.InsertKeyFrame(1.0, 1.0)?;
        reveal.SetDelayTime(time_span(OUTGOING_FADE_DURATION))?;
        reveal.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
        reveal.SetDuration(time_span(Duration::from_millis(1)))?;

        // Incoming 300 ms Fluent-decelerate slide-up, delayed by the exact same 150 ms on the GPU clock.
        let slide = create_slide_animation(compositor, OUTGOING_FADE_DURATION)?;

        let batch = compositor.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        from_visual.StartAnimation(&HSTRING::from(OPACITY_PROPERTY), &fade_out)?;
        to_visual.StartAnimation(&HSTRING::from(OPACITY_PROPERTY), &reveal)?;
        to_visual.StartAnimation(&HSTRING::from(TRANSLATION_Y_PROPERTY), &slide)?;
        batch.End()?;
        attach_finish_listener(batch, shared, id)
    };
    finish_batch_setup(run(), shared, id, "page switch")
}

fn create_slide_animation(compositor: &Compositor, delay: Duration) -> windows_core::Result<ScalarKeyFrameAnimation> {
    let easing = compositor.CreateCubicBezierEasingFunction(Vector2 { x: 0.1, y: 0.9 }, Vector2 { x: 0.2, y: 1.0 })?;
    let anim = compositor.CreateScalarKeyFrameAnimation()?;
    anim.InsertKeyFrame(0.0, INCOMING_OFFSET_Y)?;
    anim.InsertKeyFrameWithEasingFunction(1.0, 0.0, &easing)?;
    anim.SetDuration(time_span(INCOMING_SLIDE_DURATION))?;
    if !delay.is_zero() {
        anim.SetDelayTime(time_span(delay))?;
        anim.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
    }
    Ok(anim)
}

fn attach_finish_listener(
    batch: crate::winui::bindings::CompositionScopedBatch,
    shared: &Rc<RefCell<AnimatorState>>,
    id: u64,
) -> windows_core::Result<EventRevoker> {
    let shared_cb = UiThread::new(Rc::clone(shared));
    batch.Completed(move |_, _| {
        let shared = shared_cb.get();
        let sender = {
            let state = shared.borrow();
            let still_active = matches!(
                state.transition,
                Some(PageTransition::Initial { id: cur, .. } | PageTransition::Switch { id: cur, .. }) if cur == id
            );
            if !still_active {
                return;
            }
            state.sender.clone()
        };
        dispatch_sync(Msg::PageTransitionFinish(id), sender);
    })
}

fn finish_batch_setup(
    result: windows_core::Result<EventRevoker>,
    shared: &Rc<RefCell<AnimatorState>>,
    id: u64,
    label: &str,
) -> bool {
    match result {
        Ok(revoker) => {
            let mut state = shared.borrow_mut();
            state.batch = Some(revoker);
            arm_fallback_finish(id, state.sender.clone());
            true
        }
        Err(error) => {
            log::warn!("GPU {label} animation failed: {error}");
            false
        }
    }
}

fn snap_visual_to_rest(compositor: &Compositor, visual: &Visual) {
    let prop = HSTRING::from(TRANSLATION_Y_PROPERTY);
    _ = visual.StopAnimation(&HSTRING::from(OPACITY_PROPERTY));
    _ = visual.StopAnimation(&prop);
    _ = visual.SetOpacity(1.0);
    if let Ok(anim) = compositor.CreateScalarKeyFrameAnimation()
        && anim.InsertKeyFrame(0.0, 0.0).is_ok()
        && anim.InsertKeyFrame(1.0, 0.0).is_ok()
        && anim.SetDuration(time_span(Duration::from_millis(1))).is_ok()
    {
        _ = visual.StartAnimation(&prop, &anim);
    }
}

fn dispatch_sync(msg: Msg, sender: Option<LocalSender<Msg>>) {
    if crate::app::apply_sync(msg.clone()) {
        if let Some(sender) = sender {
            let _ = sender.send(Msg::SyncRender);
        }
    } else if let Some(sender) = sender {
        let _ = sender.send(msg);
    }
}

fn arm_fallback_finish(id: u64, sender: Option<LocalSender<Msg>>) {
    crate::ui_thread::set_timer(TIMER_TRANSITION_FALLBACK, FALLBACK_TIMEOUT, move || {
        dispatch_sync(Msg::PageTransitionFinish(id), sender);
    });
}

fn time_span(duration: Duration) -> windows_time::TimeSpan {
    windows_time::TimeSpan {
        duration: (duration.as_nanos() / 100) as i64,
    }
}
