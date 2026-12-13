//! Smooth, layout-synced expand/collapse animation for WinUI 3's `Expander`.
//!
//! Stock WinUI 3 flips `ExpanderContent.Visibility` on frame 0 of `ExpandDown` (and only at the end of `CollapseUp`)
//! while animating a `RenderTransform` slide, so every sibling below the expander in a `StackPanel` snaps immediately
//! instead of gliding with the drawer.
//!
//! Instead, `expander.xaml` puts `ExpanderContent` inside `ExpanderContentHost` (a `StackPanel`, so `ExpanderContent`
//! always measures at its full natural height `H`) inside `ExpanderContentClip` (which carries WinUI's GPU `InsetClip`).
//! On each `CompositionTarget::Rendering` tick during an expand or collapse, we set:
//! - `ExpanderContentClip.Height = h`
//! - `ExpanderContentHost.Margin.Top = h - H`
//!
//! Both happen in the same layout pass, so the bottom edge of `ExpanderContent` stays at `(h - H) + H = h`, clipped
//! cleanly under the header, while every card below the expander glides pixel-for-pixel in lockstep. Once settled open,
//! `ExpanderContentClip.Height` resets to `NaN` (`Auto`) so dynamic content changes (window resize, BIOS rows, update
//! progress bar) resize freely without clipping.
//!
//! When expanding an expander whose revealed content extends below the enclosing `ScrollViewer`'s viewport (such as
//! About OpenSense at the bottom of Settings), the `ScrollViewer` smoothly follows the growing bottom edge unless the
//! user interacts with the mouse wheel, touchpad, scrollbar, or scroll keys.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::UI::ViewManagement::UISettings;
use windows_core::{EventRevoker, HSTRING, IInspectable, Interface, Result};
use windows_reference::IReference;

use super::UiThread;
use super::bindings::{
    CompositionTarget, DependencyObject, DependencyProperty, DependencyPropertyChangedCallback, ExpandDirection,
    Expander, FrameworkElement, Point, PropertyChangedCallback, PropertyMetadata, ResourceDictionary, ScrollViewer,
    Setter, Size, Style, Thickness, TypeKind, TypeName, UIElement, Visibility, VisualTreeHelper,
};

/// Matches WinUI's `ExpandDown` duration (`0:0:0.333`).
const EXPAND_DURATION: Duration = Duration::from_millis(333);
/// Brisk retract that still lets lower cards smoothly decelerate into place.
const COLLAPSE_DURATION: Duration = Duration::from_millis(200);
/// Minimum proportional duration when reversing an animation mid-flight.
const MIN_RETARGET_RATIO: f64 = 0.15;
/// Matches `theme::page_padding().bottom` so bottom expanders settle with natural breathing room.
const BOTTOM_SCROLL_MARGIN: f64 = 36.0;
/// Tolerance (DIPs) before an unexpected `ScrollViewer.VerticalOffset` change counts as user scrolling.
const USER_SCROLL_TOLERANCE: f64 = 2.0;

/// WinUI's `ExpandDown` decelerate spline (`KeySpline="0.0, 0.0, 0.0, 1.0"`).
const EASE_X1: f64 = 0.0;
const EASE_Y1: f64 = 0.0;
const EASE_X2: f64 = 0.0;
const EASE_Y2: f64 = 1.0;

const ZERO_THICKNESS: Thickness = Thickness {
    Left: 0.0,
    Top: 0.0,
    Right: 0.0,
    Bottom: 0.0,
};

thread_local! {
    static SMOOTH_EXPANDER_DP: RefCell<Option<DependencyProperty>> = const { RefCell::new(None) };
    static NEXT_ID: RefCell<u64> = const { RefCell::new(1) };
    static EXPANDERS: RefCell<HashMap<u64, ExpanderEntry>> = RefCell::new(HashMap::new());
    static RENDERING: RefCell<Option<EventRevoker>> = const { RefCell::new(None) };
}

struct TemplateParts {
    clip: FrameworkElement,
    host: FrameworkElement,
    content: FrameworkElement,
}

/// Tracks the enclosing `ScrollViewer` while an expander opens near the bottom of the viewport, cancelling immediately
/// if the user touches the mouse wheel or scrolls by any other input.
struct ScrollFollow {
    scroller: ScrollViewer,
    user_intervened: Rc<Cell<bool>>,
    _content_wheel: Option<EventRevoker>,
    _scroller_wheel: Option<EventRevoker>,
    _direct_manipulation: Option<EventRevoker>,
    start_offset: f64,
    prev_observed: f64,
    last_target: f64,
    header_top: f64,
    header_h: f64,
    from_h: f64,
    max_delta: f64,
}

struct ActiveAnimation {
    expanding: bool,
    from_h: f64,
    current_h: f64,
    content_h: f64,
    start: Instant,
    duration: Duration,
    scroll_follow: Option<ScrollFollow>,
}

struct ExpanderEntry {
    is_expanded_token: i64,
    _loaded: EventRevoker,
    _unloaded: EventRevoker,
    parts: Option<TemplateParts>,
    anim: Option<ActiveAnimation>,
}

/// Registers the attached property on `Expander`'s implicit style in `dictionary` so every expander in the app gets
/// smooth layout-synced expand/collapse animation automatically.
pub fn attach(dictionary: &ResourceDictionary) -> Result<()> {
    let callback = PropertyChangedCallback::new(|sender, _| {
        if let Some(obj) = sender.as_ref()
            && let Ok(expander) = obj.cast::<Expander>()
            && let Err(error) = register_expander(&expander)
        {
            log::warn!("Could not attach smooth expander animation: {error}");
        }
        Ok(())
    });
    let default_value: IInspectable = IReference::from(false).into();
    let metadata = PropertyMetadata::CreateWithDefaultValueAndCallback(&default_value, &callback)?;
    let dp = DependencyProperty::RegisterAttached(
        &HSTRING::from("OpenSenseSmoothExpander"),
        &TypeName {
            Name: HSTRING::from("Boolean"),
            Kind: TypeKind::Primitive,
        },
        &TypeName {
            Name: HSTRING::from("Microsoft.UI.Xaml.Controls.Expander"),
            Kind: TypeKind::Metadata,
        },
        &metadata,
    )?;
    SMOOTH_EXPANDER_DP.with(|slot| *slot.borrow_mut() = Some(dp.clone()));

    let true_value: IInspectable = IReference::from(true).into();
    let setter = Setter::CreateInstance(&dp, &true_value)?;
    let iter = dictionary.First()?;
    while iter.HasCurrent()? {
        let pair = iter.Current()?;
        if let Ok(style) = pair.Value()?.cast::<Style>()
            && style
                .TargetType()
                .is_ok_and(|t| t.Name == "Microsoft.UI.Xaml.Controls.Expander")
        {
            style.Setters()?.Append(&setter)?;
            break;
        }
        _ = iter.MoveNext()?;
    }
    Ok(())
}

fn register_expander(expander: &Expander) -> Result<()> {
    let id = NEXT_ID.with(|next| {
        let mut next = next.borrow_mut();
        let id = *next;
        *next += 1;
        id
    });

    let is_expanded_dp = Expander::IsExpandedProperty()?;
    let dp_cb = DependencyPropertyChangedCallback::new(move |sender, _| {
        if let Some(obj) = sender.as_ref()
            && let Ok(expander) = obj.cast::<Expander>()
        {
            on_is_expanded_changed(id, &expander);
        }
        Ok(())
    });
    let is_expanded_token = expander.RegisterPropertyChangedCallback(&is_expanded_dp, &dp_cb)?;

    let loaded = expander.Loaded(move |sender, _| {
        if let Some(obj) = sender.as_ref()
            && let Ok(expander) = obj.cast::<Expander>()
        {
            on_loaded(id, &expander);
        }
    })?;

    let unloaded = expander.Unloaded(move |sender, _| {
        let expander = sender.as_ref().and_then(|obj| obj.cast::<Expander>().ok());
        on_unloaded(id, expander.as_ref());
    })?;

    EXPANDERS.with(|map| {
        map.borrow_mut().insert(
            id,
            ExpanderEntry {
                is_expanded_token,
                _loaded: loaded,
                _unloaded: unloaded,
                parts: None,
                anim: None,
            },
        );
    });

    // If the style attached after the control was already loaded, sync immediately.
    if expander.IsLoaded().unwrap_or(false) {
        on_loaded(id, expander);
    }
    Ok(())
}

fn on_loaded(id: u64, expander: &Expander) {
    if expander.ExpandDirection().unwrap_or(ExpandDirection::Down) != ExpandDirection::Down {
        return;
    }
    let expanded = expander.IsExpanded().unwrap_or(false);
    let parts = find_template_parts(expander);
    EXPANDERS.with(|map| {
        if let Some(entry) = map.borrow_mut().get_mut(&id) {
            entry.anim = None;
            if let Some(parts) = parts {
                snap_state(&parts, expanded);
                entry.parts = Some(parts);
            }
        }
    });
    sync_rendering();
}

fn on_unloaded(id: u64, expander: Option<&Expander>) {
    let removed = EXPANDERS.with(|map| map.borrow_mut().remove(&id));
    if let Some(entry) = removed {
        if let Some(expander) = expander
            && let Ok(dp) = Expander::IsExpandedProperty()
        {
            _ = expander.UnregisterPropertyChangedCallback(&dp, entry.is_expanded_token);
        }
        if let Some(parts) = &entry.parts {
            let expanded = expander.and_then(|e| e.IsExpanded().ok()).unwrap_or(false);
            snap_state(parts, expanded);
        }
    }
    sync_rendering();
}

fn on_is_expanded_changed(id: u64, expander: &Expander) {
    if expander.ExpandDirection().unwrap_or(ExpandDirection::Down) != ExpandDirection::Down {
        return;
    }
    let expanded = expander.IsExpanded().unwrap_or(false);
    // Before Loaded fires (initial mount with `is_expanded(true)`), `on_loaded` snaps without animating.
    if !expander.IsLoaded().unwrap_or(false) {
        return;
    }

    let width = expander.ActualWidth().unwrap_or(0.0);
    let animate = animations_enabled() && width.is_finite() && width > 0.0;

    EXPANDERS.with(|map| {
        let mut map = map.borrow_mut();
        let Some(entry) = map.get_mut(&id) else {
            return;
        };
        if entry.parts.is_none() {
            entry.parts = find_template_parts(expander);
        }
        let Some(parts) = entry.parts.as_ref() else {
            return;
        };

        if !animate {
            entry.anim = None;
            if expanded {
                let content_h = measure_content_height(parts, width);
                let mut follow = begin_scroll_follow(expander, 0.0, content_h);
                snap_state(parts, true);
                if let Some(scroll) = follow.as_mut() {
                    let final_h = current_content_height(parts).unwrap_or(content_h);
                    step_scroll_follow(scroll, final_h, final_h);
                }
            } else {
                snap_state(parts, false);
            }
            return;
        }

        let prev_anim = entry.anim.take();
        if expanded {
            let content_h = measure_content_height(parts, width);
            if content_h <= 0.0 {
                snap_state(parts, true);
                return;
            }
            let from_h = prev_anim.map_or(0.0, |a| a.current_h.clamp(0.0, content_h));
            let remaining = ((content_h - from_h) / content_h).clamp(MIN_RETARGET_RATIO, 1.0);
            let duration = Duration::from_secs_f64(EXPAND_DURATION.as_secs_f64() * remaining);
            let scroll_follow = begin_scroll_follow(expander, from_h, content_h);
            apply_frame(parts, from_h, content_h);
            entry.anim = Some(ActiveAnimation {
                expanding: true,
                from_h,
                current_h: from_h,
                content_h,
                start: Instant::now(),
                duration,
                scroll_follow,
            });
        } else {
            let content_h = prev_anim
                .as_ref()
                .map(|a| a.content_h)
                .filter(|&h| h.is_finite() && h > 0.0)
                .or_else(|| current_content_height(parts))
                .unwrap_or(0.0);
            if content_h <= 0.0 {
                snap_state(parts, false);
                return;
            }
            let from_h = prev_anim.map_or(content_h, |a| a.current_h.clamp(0.0, content_h));
            let remaining = (from_h / content_h).clamp(MIN_RETARGET_RATIO, 1.0);
            let duration = Duration::from_secs_f64(COLLAPSE_DURATION.as_secs_f64() * remaining);
            _ = parts.content.SetVisibility(Visibility::Visible);
            apply_frame(parts, from_h, content_h);
            entry.anim = Some(ActiveAnimation {
                expanding: false,
                from_h,
                current_h: from_h,
                content_h,
                start: Instant::now(),
                duration,
                scroll_follow: None,
            });
        }
    });

    sync_rendering();
}

fn on_rendering() {
    let now = Instant::now();
    let mut still_active = false;

    EXPANDERS.with(|map| {
        let mut map = map.borrow_mut();
        for entry in map.values_mut() {
            let (Some(parts), Some(anim)) = (entry.parts.as_ref(), entry.anim.as_mut()) else {
                continue;
            };
            // Track live content height in case content changes while animating (e.g. BIOS rows loading).
            if let Some(live_h) = current_content_height(parts) {
                anim.content_h = live_h;
            }
            let raw_t = if anim.duration.is_zero() {
                1.0
            } else {
                (now.saturating_duration_since(anim.start).as_secs_f64() / anim.duration.as_secs_f64()).clamp(0.0, 1.0)
            };

            if raw_t >= 1.0 {
                let expanded = anim.expanding;
                let final_h = anim.content_h;
                let mut scroll_follow = anim.scroll_follow.take();
                entry.anim = None;
                snap_state(parts, expanded);
                if expanded && let Some(scroll) = scroll_follow.as_mut() {
                    step_scroll_follow(scroll, final_h, final_h);
                }
            } else {
                let eased = cubic_bezier(EASE_X1, EASE_Y1, EASE_X2, EASE_Y2, raw_t);
                let target_h = if anim.expanding { anim.content_h } else { 0.0 };
                let h = (anim.from_h + (target_h - anim.from_h) * eased).clamp(0.0, anim.content_h);
                anim.current_h = h;
                apply_frame(parts, h, anim.content_h);
                if let Some(scroll) = anim.scroll_follow.as_mut()
                    && !step_scroll_follow(scroll, h, anim.content_h)
                {
                    anim.scroll_follow = None;
                }
                still_active = true;
            }
        }
    });

    if !still_active {
        sync_rendering();
    }
}

fn sync_rendering() {
    let any_active = EXPANDERS.with(|map| map.borrow().values().any(|entry| entry.anim.is_some()));
    RENDERING.with(|slot| {
        let mut slot = slot.borrow_mut();
        if any_active && slot.is_none() {
            match CompositionTarget::Rendering(|_, _| on_rendering()) {
                Ok(revoker) => *slot = Some(revoker),
                Err(error) => log::warn!("Expander animation can't subscribe to frames: {error}"),
            }
        } else if !any_active {
            slot.take();
        }
    });
}

/// Sets up scroll-following if expanding `expander` to `content_h` will push its bottom edge below the enclosing
/// `ScrollViewer`'s viewport. Returns `None` when the expanded content already fits inside the viewport.
fn begin_scroll_follow(expander: &Expander, from_h: f64, content_h: f64) -> Option<ScrollFollow> {
    let scroller = find_ancestor_scroll_viewer(expander)?;
    let viewport_h = scroller.ViewportHeight().ok().filter(|&v| v.is_finite() && v > 0.0)?;
    let start_offset = scroller.VerticalOffset().ok().filter(|&v| v.is_finite())?;
    let scroller_el: UIElement = scroller.cast().ok()?;
    let origin = expander
        .TransformToVisual(&scroller_el)
        .ok()?
        .TransformPoint(Point { X: 0.0, Y: 0.0 })
        .ok()?;
    let header_top = f64::from(origin.Y);
    if !header_top.is_finite() {
        return None;
    }
    let header_h = (expander.ActualHeight().ok().filter(|&h| h.is_finite())? - from_h).max(0.0);
    let max_delta = header_top.max(0.0);
    let final_delta = compute_scroll_delta(
        header_top, header_h, from_h, content_h, content_h, viewport_h, max_delta,
    );
    if final_delta <= 0.5 {
        return None;
    }

    let user_intervened = Rc::new(Cell::new(false));
    let make_wheel_flag = || UiThread::new(Rc::clone(&user_intervened));

    // Hook PointerWheelChanged on the ScrollViewer's content so wheel input is observed before ScrollViewer handles it.
    let content_wheel = scroller
        .Content()
        .ok()
        .and_then(|c| c.cast::<UIElement>().ok())
        .and_then(|el| {
            let flag = make_wheel_flag();
            el.PointerWheelChanged(move |_, _| flag.get().set(true)).ok()
        });
    let scroller_wheel = {
        let flag = make_wheel_flag();
        scroller.PointerWheelChanged(move |_, _| flag.get().set(true)).ok()
    };
    let direct_manipulation = {
        let flag = make_wheel_flag();
        scroller
            .DirectManipulationStarted(move |_, _| flag.get().set(true))
            .ok()
    };

    Some(ScrollFollow {
        scroller,
        user_intervened,
        _content_wheel: content_wheel,
        _scroller_wheel: scroller_wheel,
        _direct_manipulation: direct_manipulation,
        start_offset,
        prev_observed: start_offset,
        last_target: start_offset,
        header_top,
        header_h,
        from_h,
        max_delta,
    })
}

/// Advances the enclosing `ScrollViewer` to keep the growing drawer bottom edge visible.
/// Returns `false` if the user intervened and auto-scrolling should stop for the rest of this expand.
fn step_scroll_follow(scroll: &mut ScrollFollow, current_h: f64, content_h: f64) -> bool {
    if scroll.user_intervened.get() {
        return false;
    }
    let Ok(current_offset) = scroll.scroller.VerticalOffset() else {
        return false;
    };
    // Detect non-wheel user scrolling (scrollbar thumb drag, keyboard PageUp/Down, touch).
    let min_expected = scroll.prev_observed.min(scroll.start_offset) - USER_SCROLL_TOLERANCE;
    let max_expected = scroll.last_target + USER_SCROLL_TOLERANCE;
    if current_offset < min_expected || current_offset > max_expected {
        return false;
    }
    scroll.prev_observed = scroll.prev_observed.max(current_offset);

    // Flush layout so `ScrollableHeight` reflects the new `ExpanderContentClip.Height` on this exact frame.
    _ = scroll.scroller.UpdateLayout();
    let viewport_h = scroll.scroller.ViewportHeight().unwrap_or(0.0);
    let scrollable_h = scroll.scroller.ScrollableHeight().unwrap_or(0.0);
    if !viewport_h.is_finite() || viewport_h <= 0.0 || !scrollable_h.is_finite() || scrollable_h <= 0.0 {
        return true;
    }

    let delta = compute_scroll_delta(
        scroll.header_top,
        scroll.header_h,
        scroll.from_h,
        current_h,
        content_h,
        viewport_h,
        scroll.max_delta,
    );
    let target = (scroll.start_offset + delta).min(scrollable_h);
    if target > scroll.last_target + 0.25 {
        _ = scroll
            .scroller
            .ChangeViewWithOptionalAnimation(None, Some(target), None, true);
        scroll.last_target = target;
    }
    true
}

/// Computes the downward scroll offset delta at drawer height `h` so the bottom of the drawer (plus bottom page padding)
/// stays inside `viewport_h` without ever jumping on frame 0 or pushing the expander header off the top.
fn compute_scroll_delta(
    header_top: f64,
    header_h: f64,
    from_h: f64,
    h: f64,
    content_h: f64,
    viewport_h: f64,
    max_delta: f64,
) -> f64 {
    let base_delta = (header_top + header_h + h + BOTTOM_SCROLL_MARGIN - viewport_h).max(0.0);
    let initial_overflow = (header_top + header_h + from_h + BOTTOM_SCROLL_MARGIN - viewport_h).max(0.0);
    let progress = if content_h > from_h {
        ((h - from_h) / (content_h - from_h)).clamp(0.0, 1.0)
    } else {
        1.0
    };
    (base_delta - initial_overflow * (1.0 - progress)).clamp(0.0, max_delta)
}

fn find_ancestor_scroll_viewer(expander: &Expander) -> Option<ScrollViewer> {
    let mut node: DependencyObject = expander.cast().ok()?;
    for _ in 0..64 {
        let parent = VisualTreeHelper::GetParent(&node).ok()?;
        if let Ok(scroller) = parent.cast::<ScrollViewer>() {
            return Some(scroller);
        }
        node = parent;
    }
    None
}

fn apply_frame(parts: &TemplateParts, clip_height: f64, content_height: f64) {
    let h = clip_height.clamp(0.0, content_height);
    let top = (h - content_height).min(0.0);
    _ = parts.clip.SetHeight(h);
    _ = parts.host.SetMargin(Thickness {
        Left: 0.0,
        Top: top,
        Right: 0.0,
        Bottom: 0.0,
    });
}

fn snap_state(parts: &TemplateParts, expanded: bool) {
    _ = parts.content.SetVisibility(if expanded {
        Visibility::Visible
    } else {
        Visibility::Collapsed
    });
    _ = parts.clip.SetHeight(f64::NAN);
    _ = parts.host.SetMargin(ZERO_THICKNESS);
}

/// Makes `ExpanderContent` visible and synchronously measures its natural height at `width` so frame 0 of the very
/// first expand already knows the target height.
fn measure_content_height(parts: &TemplateParts, width: f64) -> f64 {
    _ = parts.content.SetVisibility(Visibility::Visible);
    _ = parts.host.SetMargin(ZERO_THICKNESS);
    _ = parts.content.Measure(Size {
        Width: width as f32,
        Height: f32::INFINITY,
    });
    parts
        .content
        .DesiredSize()
        .ok()
        .map(|s| f64::from(s.Height))
        .filter(|&h| h.is_finite() && h > 0.0)
        .or_else(|| current_content_height(parts))
        .unwrap_or(0.0)
}

fn current_content_height(parts: &TemplateParts) -> Option<f64> {
    parts
        .content
        .ActualHeight()
        .ok()
        .filter(|&h| h.is_finite() && h > 0.0)
        .or_else(|| {
            parts
                .content
                .DesiredSize()
                .ok()
                .map(|s| f64::from(s.Height))
                .filter(|&h| h.is_finite() && h > 0.0)
        })
}

fn find_template_parts(expander: &Expander) -> Option<TemplateParts> {
    let root: DependencyObject = expander.cast().ok()?;
    let mut clip = None;
    let mut host = None;
    let mut content = None;

    let mut queue = VecDeque::new();
    queue.push_back(root);
    let mut visited = 0;
    while let Some(node) = queue.pop_front() {
        if let Ok(fe) = node.cast::<FrameworkElement>()
            && let Ok(name) = fe.Name()
        {
            // Skip descending into the header card; the clip/host/content are siblings of ExpanderHeader.
            if name == "ExpanderHeader" {
                continue;
            }
            if name == "ExpanderContentClip" {
                clip = Some(fe);
            } else if name == "ExpanderContentHost" {
                host = Some(fe);
            } else if name == "ExpanderContent" {
                content = Some(fe);
            }
            if clip.is_some() && host.is_some() && content.is_some() {
                break;
            }
        }
        visited += 1;
        if visited >= 256 {
            break;
        }
        let Ok(count) = VisualTreeHelper::GetChildrenCount(&node) else {
            continue;
        };
        for i in 0..count {
            if let Ok(child) = VisualTreeHelper::GetChild(&node, i) {
                queue.push_back(child);
            }
        }
    }

    Some(TemplateParts {
        clip: clip?,
        host: host?,
        content: content?,
    })
}

fn animations_enabled() -> bool {
    UISettings::new()
        .and_then(|settings| settings.AnimationsEnabled())
        .unwrap_or(true)
}

/// Evaluates a CSS / XAML `KeySpline` cubic-bezier curve `(x1, y1, x2, y2)` at progress `x` in `[0, 1]`.
fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    // Solve B_x(u) = x using Newton-Raphson with bisection fallback.
    let mut lo = 0.0;
    let mut hi = 1.0;
    let mut u = x;
    for _ in 0..12 {
        let bx = sample_bezier(x1, x2, u);
        let err = bx - x;
        if err.abs() < 1e-6 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let d = sample_bezier_derivative(x1, x2, u);
        let next = if d.abs() > 1e-6 { u - err / d } else { 0.5 * (lo + hi) };
        u = if next > lo && next < hi { next } else { 0.5 * (lo + hi) };
    }
    sample_bezier(y1, y2, u).clamp(0.0, 1.0)
}

fn sample_bezier(p1: f64, p2: f64, u: f64) -> f64 {
    let inv = 1.0 - u;
    3.0 * inv * inv * u * p1 + 3.0 * inv * u * u * p2 + u * u * u
}

fn sample_bezier_derivative(p1: f64, p2: f64, u: f64) -> f64 {
    let inv = 1.0 - u;
    3.0 * inv * inv * p1 + 6.0 * inv * u * (p2 - p1) + 3.0 * u * u * (1.0 - p2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cubic_bezier_boundaries_and_monotonicity() {
        assert_eq!(cubic_bezier(EASE_X1, EASE_Y1, EASE_X2, EASE_Y2, 0.0), 0.0);
        assert_eq!(cubic_bezier(EASE_X1, EASE_Y1, EASE_X2, EASE_Y2, 1.0), 1.0);
        let mut prev = 0.0;
        for step in 1..=100 {
            let x = f64::from(step) / 100.0;
            let y = cubic_bezier(EASE_X1, EASE_Y1, EASE_X2, EASE_Y2, x);
            assert!(y >= prev, "curve must be monotonic at x={x}: {y} < {prev}");
            prev = y;
        }
        // Decelerate curve (0, 0, 0, 1) rises faster than linear early on (at x = 0.125, u = 0.5, y = 0.5).
        let y = cubic_bezier(0.0, 0.0, 0.0, 1.0, 0.125);
        assert!((y - 0.5).abs() < 1e-4, "expected ~0.5 at x=0.125, got {y}");
    }

    #[test]
    fn scroll_delta_tracks_bottom_expander_without_jumping() {
        let viewport = 750.0;
        let header_h = 68.0;
        let content_h = 140.0;

        // 1. Expander well inside viewport: never scrolls.
        assert_eq!(
            compute_scroll_delta(200.0, header_h, 0.0, content_h, content_h, viewport, 200.0),
            0.0
        );

        // 2. Bottom expander sitting right above the 36 px page bottom padding: scrolls 1:1 with `h`.
        let bottom_top = viewport - BOTTOM_SCROLL_MARGIN - header_h;
        assert_eq!(
            compute_scroll_delta(bottom_top, header_h, 0.0, 0.0, content_h, viewport, bottom_top),
            0.0
        );
        assert_eq!(
            compute_scroll_delta(bottom_top, header_h, 0.0, 50.0, content_h, viewport, bottom_top),
            50.0
        );
        assert_eq!(
            compute_scroll_delta(bottom_top, header_h, 0.0, content_h, content_h, viewport, bottom_top),
            content_h
        );

        // 3. Header tucked closer than 36 px to the bottom: starts at 0 (no frame-0 jump) and ends at full overflow.
        let tucked_top = viewport - 10.0 - header_h;
        assert_eq!(
            compute_scroll_delta(tucked_top, header_h, 0.0, 0.0, content_h, viewport, tucked_top),
            0.0
        );
        let expected_final = content_h + (BOTTOM_SCROLL_MARGIN - 10.0);
        assert!(
            (compute_scroll_delta(tucked_top, header_h, 0.0, content_h, content_h, viewport, tucked_top)
                - expected_final)
                .abs()
                < 1e-6
        );

        // 4. Tall expander: never scrolls past header_top (keeps the header visible at the top).
        let near_top = 40.0;
        assert_eq!(
            compute_scroll_delta(near_top, header_h, 0.0, 900.0, 900.0, viewport, near_top),
            near_top
        );
    }
}
