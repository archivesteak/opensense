//! A laptop keyboard lit by zones, drawn from the chosen layout. A keyboard on the embedded controller plays its effect
//! as the controller does ([`KeyboardAnimation`]): the frames it sends the keyboard, when it sends them, in the colours
//! it sends. Other zoned keyboards show a still likeness of their effect. Zone 4 is the keypad and the main block is
//! split in three, as Acer's software draws four zones; the light of two zones mixes over about a key where they meet.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use opensense_contract::hardware::{KeyboardEffect, RgbColor};
use opensense_contract::lighting::{KeyboardLayout, LightingSettings};
use opensense_core::lighting::animation::{self, KeyboardAnimation};
use windows_core::EventRevoker;
use windows_reactor::{
    Border, Callback, Component, ComponentContext, ElementObservation, ElementRef, Grid, View, ViewContext,
};

use super::canvas::{Color, HostedSurface, Painter, Palette, Path};
use super::keyboard_layouts::{self, Rect};
use super::lighting_preview::{LightLook, hue, unlit};
use crate::winui::bindings::CompositionTarget;

/// The keypad starts here, in key units across the layout.
const PAD_LEFT: f64 = 15.25;

const MAIN_WIDTH: f64 = 15.0;

/// Where four zones meet: at about 30 % and 65 % of the main block (NitroSense's and PredatorSense's drawings), then
/// the keypad.
const FOUR_ZONE_EDGES: [f64; 3] = [4.5, 9.75, PAD_LEFT];

/// How wide, in keys, the light of two zones mixes.
const BLEND: f64 = 1.0;

/// After a stall (a busy UI thread) the preview catches up by at most this many runs, then goes on from there.
const MAX_CATCH_UP: i64 = 100;

/// The keyboard doesn't take up new settings at once; the preview waits as long before it does.
const HARDWARE_DELAY: Duration = Duration::from_millis(30);

#[derive(Clone, PartialEq)]
pub struct KeyboardPreviewInput {
    pub look: LightLook,
    pub layout: KeyboardLayout,
    /// What goes to the light: the settings the controller's model plays.
    pub settings: Option<LightingSettings>,
    /// The light is the embedded controller's keyboard, whose effects the preview plays.
    pub animated: bool,
    /// Changes whenever anything the preview shows changes.
    pub revision: u64,
    /// The window is on screen: nobody sees the frames otherwise.
    pub shown: bool,
    pub palette: Palette,
    /// The preview showed a change: the zones' buttons take up their colours with it.
    pub on_shown: Callback<()>,
}

pub struct KeyboardPreview {
    preview: Rc<RefCell<Preview>>,
    host: ElementRef<Grid>,
    _host: ElementObservation,
}

struct Preview {
    input: KeyboardPreviewInput,
    /// The look the preview shows (taken from the input when a change falls due).
    look: LightLook,
    animation: KeyboardAnimation,
    drawn: [RgbColor; animation::ZONE_COUNT],
    clock: Instant,
    runs_done: i64,
    ticking: bool,
    /// When the last change is due on screen, while one waits.
    pending_at: Option<Instant>,
    surface: HostedSurface,
    /// Cached keycap geometry group for the current `(layout, zones == 4, size, graphics_generation)`.
    cached_geometry: Option<CachedGeometry>,
}

struct CachedGeometry {
    layout: KeyboardLayout,
    four_zones: bool,
    size_bits: (u32, u32),
    graphics_generation: u64,
    bounds: Rect,
    unit: f64,
    origin_x: f64,
    shapes: Path,
}

thread_local! {
    static PREVIEWS: RefCell<Vec<Weak<RefCell<Preview>>>> = const { RefCell::new(Vec::new()) };
    /// WinUI's per-frame event, while a preview ticks.
    static RENDERING: RefCell<Option<EventRevoker>> = const { RefCell::new(None) };
}

impl Component for KeyboardPreview {
    type Input = KeyboardPreviewInput;
    type Message = ();

    fn create(input: &KeyboardPreviewInput, _: &ComponentContext<Self>) -> Self {
        let preview = Rc::new(RefCell::new(Preview {
            input: input.clone(),
            look: input.look.clone(),
            animation: KeyboardAnimation::new(),
            drawn: [RgbColor::BLACK; animation::ZONE_COUNT],
            clock: Instant::now(),
            runs_done: 0,
            ticking: false,
            pending_at: None,
            surface: HostedSurface::default(),
            cached_geometry: None,
        }));
        PREVIEWS.with(|previews| previews.borrow_mut().push(Rc::downgrade(&preview)));
        preview.borrow_mut().update();

        let host = ElementRef::<Grid>::new();
        let weak = Rc::downgrade(&preview);
        let reference = host.clone();
        let observation = host.observe_composition_host(move |event| {
            let Some(preview) = weak.upgrade() else { return };
            let mut preview = preview.borrow_mut();
            if preview.surface.on_event(event, &reference) {
                preview.redraw();
            }
        });
        Self {
            preview,
            host,
            _host: observation,
        }
    }

    fn input_changed(&mut self, input: &KeyboardPreviewInput, _: &ComponentContext<Self>) {
        let mut preview = self.preview.borrow_mut();
        let old = std::mem::replace(&mut preview.input, input.clone());
        if old.revision != input.revision {
            preview.update_later();
        } else if old.shown != input.shown {
            preview.update_ticking();
        }
        if old.palette != input.palette || old.layout != input.layout {
            preview.redraw();
        }
    }

    fn update(&mut self, _: (), _: &ComponentContext<Self>) {}

    fn view(&self, _: &KeyboardPreviewInput, _: &mut ViewContext<Self>) -> View {
        Border::new().content(Grid::new().element_ref(&self.host)).into()
    }
}

impl Drop for KeyboardPreview {
    fn drop(&mut self) {
        if let Ok(mut preview) = self.preview.try_borrow_mut() {
            preview.ticking = false;
        }
        update_rendering(false);
    }
}

impl Preview {
    /// A setting changed: shown after [`HARDWARE_DELAY`], as the keyboard shows it, timed on the preview's own clock.
    /// Continuous drags keep the existing deadline rather than resetting it so the preview updates smoothly instead of
    /// freezing until the pointer stops.
    fn update_later(&mut self) {
        if !self.input.shown {
            self.update();
            return;
        }
        schedule_pending(&mut self.pending_at, Instant::now());
        self.update_ticking();
    }

    /// Hands the settings to the controller's model, as the service sends them to the keyboard, and has the page's
    /// zone colours change with it.
    fn update(&mut self) {
        self.pending_at = None;
        self.input.on_shown.call(());
        self.look = self.input.look.clone();
        if self.input.animated
            && let Some(settings) = &self.input.settings
        {
            self.animation.show(settings, self.input.look.zones.len() as i32);
            // Static goes out on the controller's next run and then stays.
            if self.animation.effect() == Some(KeyboardEffect::Static) {
                self.animation.advance(1);
            }
        }
        self.update_ticking();
        self.redraw();
    }

    fn update_ticking(&mut self) {
        if self.pending_at.is_some() && !self.input.shown {
            self.update(); // nobody is watching: no need to wait
            return;
        }
        let playing = self.input.animated && !matches!(self.animation.effect(), None | Some(KeyboardEffect::Static));
        let tick = self.input.shown && (self.pending_at.is_some() || playing);
        if tick == self.ticking {
            return;
        }
        self.ticking = tick;
        if tick {
            self.clock = Instant::now();
            self.runs_done = 0;
        }
        update_rendering(tick);
    }

    /// A frame: runs the controller's effect up to now, one run per tick, handing it a waiting change between the runs
    /// where it fell due.
    fn on_rendering(&mut self) {
        let now = Instant::now();
        if let Some(at) = self.pending_at
            && now >= at
        {
            self.run_until(self.clock.elapsed().saturating_sub(now - at));
            self.update();
        }
        self.run_until(self.clock.elapsed());
    }

    fn run_until(&mut self, elapsed: Duration) {
        let due = (elapsed.as_nanos() / animation::TICK_LENGTH.as_nanos()) as i64;
        let runs = due - self.runs_done;
        if runs <= 0 {
            return;
        }
        self.runs_done = due;
        // While only a change is waited for, a still light has nothing to run.
        if !self.ticking
            || !self.input.animated
            || matches!(self.animation.effect(), None | Some(KeyboardEffect::Static))
        {
            return;
        }
        self.animation.advance(runs.min(MAX_CATCH_UP) as i32);
        if self.animation.zones() != &self.drawn {
            self.redraw();
        }
    }

    fn redraw(&mut self) {
        let Preview {
            input,
            look,
            animation,
            drawn,
            surface,
            cached_geometry,
            ..
        } = self;
        let picture = Picture {
            input: &*input,
            look: &*look,
            sent: input.animated.then(|| *animation.zones()),
        };
        if let Some(sent) = picture.sent {
            *drawn = sent;
        }
        surface.draw(&mut |painter, width, height| {
            picture.draw(painter, width, height, cached_geometry);
        });
    }
}

/// Subscribes to WinUI's frames while a preview ticks, and leaves them otherwise. `busy` is whether the preview that
/// asks (and holds itself borrowed) ticks.
fn update_rendering(busy: bool) {
    let ticking = PREVIEWS.with(|previews| {
        let mut previews = previews.borrow_mut();
        previews.retain(|p| p.strong_count() > 0);
        previews
            .iter()
            .filter_map(Weak::upgrade)
            .any(|p| p.try_borrow().map_or(busy, |p| p.ticking))
    });
    RENDERING.with(|rendering| {
        let mut rendering = rendering.borrow_mut();
        if ticking && rendering.is_none() {
            match CompositionTarget::Rendering(|_, _| on_rendering()) {
                Ok(revoker) => *rendering = Some(revoker),
                Err(error) => log::warn!("The keyboard preview can't follow the frames: {error}"),
            }
        } else if !ticking {
            rendering.take();
        }
    });
}

/// WinUI's Rendering event (UI thread).
fn on_rendering() {
    let previews: Vec<Rc<RefCell<Preview>>> =
        PREVIEWS.with(|previews| previews.borrow().iter().filter_map(Weak::upgrade).collect());
    for preview in previews {
        if let Ok(mut preview) = preview.try_borrow_mut()
            && preview.ticking
        {
            preview.on_rendering();
        }
    }
}

struct Picture<'a> {
    input: &'a KeyboardPreviewInput,
    look: &'a LightLook,
    /// The zones as the controller last sent them, for a keyboard whose effects are played.
    sent: Option<[RgbColor; animation::ZONE_COUNT]>,
}

impl Picture<'_> {
    fn draw(&self, painter: &mut Painter, width_f32: f32, height_f32: f32, cache: &mut Option<CachedGeometry>) {
        let palette = &self.input.palette;
        let zones = self.look.zones.len().clamp(1, animation::ZONE_COUNT);
        let four_zones = zones == 4;
        let size_bits = (width_f32.to_bits(), height_f32.to_bits());
        let graphics_generation = painter.graphics_generation();
        let cache_hit = cache.as_ref().is_some_and(|c| {
            c.layout == self.input.layout
                && c.four_zones == four_zones
                && c.size_bits == size_bits
                && c.graphics_generation == graphics_generation
        });
        if !cache_hit {
            let (width, height) = (f64::from(width_f32), f64::from(height_f32));
            // Four zones have the keypad as the fourth; fewer zones are a keyboard without one.
            let layout = keyboard_layouts::get(self.input.layout);
            let keys: Vec<_> = layout
                .keys
                .iter()
                .filter(|k| four_zones || k.bounds().x < PAD_LEFT)
                .collect();
            if keys.is_empty() {
                *cache = None;
                return;
            }
            let bounds = keys[1..].iter().fold(keys[0].bounds(), |a, k| a.union(&k.bounds()));
            let unit = (width / bounds.width).min(height / bounds.height);
            let origin_x = (width - bounds.width * unit) / 2.0 - bounds.x * unit;
            let origin_y = (height - bounds.height * unit) / 2.0 - bounds.y * unit;
            let inset = unit * 0.07;
            let rects: Vec<(f32, f32, f32, f32)> = keys
                .iter()
                .flat_map(|k| k.rects.iter())
                .map(|r| {
                    (
                        (origin_x + r.x * unit + inset) as f32,
                        (origin_y + r.y * unit + inset) as f32,
                        (r.width * unit - inset * 2.0).max(0.0) as f32,
                        (r.height * unit - inset * 2.0).max(0.0) as f32,
                    )
                })
                .collect();
            let shapes = painter.rounded_rects(&rects, (unit * 0.12) as f32);
            if painter.has_error() {
                *cache = None;
                return;
            }
            *cache = Some(CachedGeometry {
                layout: self.input.layout,
                four_zones,
                size_bits,
                graphics_generation,
                bounds,
                unit,
                origin_x,
                shapes,
            });
        }
        let Some(geometry) = cache.as_ref() else { return };
        let edges: Vec<f64> = if four_zones {
            FOUR_ZONE_EDGES.to_vec()
        } else {
            (1..zones).map(|i| i as f64 * MAIN_WIDTH / zones as f64).collect()
        };
        let stops = self.light_stops(zones, &edges, &geometry.bounds);
        let start = ((geometry.origin_x + geometry.bounds.x * geometry.unit) as f32, 0.0);
        let end = (
            (geometry.origin_x + geometry.bounds.right() * geometry.unit) as f32,
            0.0,
        );

        // The keys unlit, their light on top, and the light's glow around them.
        let off = unlit(palette);
        let shapes = &geometry.shapes;
        let lit = painter.record(|p| {
            let light = p.linear_gradient(&stops, start, end);
            p.fill_path_with(shapes, &light);
        });
        painter.draw_glow(
            &lit,
            (geometry.unit * 0.55) as f32,
            if palette.light { 0.35 } else { 0.8 },
        );
        painter.fill_path(shapes, off);
        painter.draw_picture(&lit);
    }

    /// The keyboard's light across its width: each zone's colour, mixing with the next over [`BLEND`] keys around their
    /// edge.
    fn light_stops(&self, zones: usize, edges: &[f64], bounds: &Rect) -> Vec<(f32, Color)> {
        let look = self.look;
        if self.sent.is_none() && look.rainbow() && look.brightness > 0.0 {
            // Rainbow effects of keyboards whose effects aren't played: the colours along the keyboard.
            let alpha = intensity(look);
            return (0..7)
                .map(|i| (i as f32 / 6.0, hue(f64::from(i) / 6.0).with_alpha(alpha)))
                .collect();
        }
        let colors = match &self.sent {
            Some(sent) => sent_colors(sent, zones),
            None => likeness_colors(look, zones),
        };
        let stop = |units: f64, color: Color| (((units - bounds.x) / bounds.width).clamp(0.0, 1.0) as f32, color);
        let mut stops = vec![stop(bounds.x, colors[0])];
        for (i, &edge) in edges.iter().enumerate() {
            stops.push(stop(edge - BLEND / 2.0, colors[i]));
            stops.push(stop(edge + BLEND / 2.0, colors[i + 1]));
        }
        stops.push(stop(bounds.right(), colors[colors.len() - 1]));
        stops
    }
}

/// The zones as the controller last sent them. A byte is the share of full light (255): the colour at full strength,
/// that opaque over the unlit key; black is an unlit key.
fn sent_colors(sent: &[RgbColor; animation::ZONE_COUNT], zones: usize) -> Vec<Color> {
    sent.iter()
        .take(zones)
        .map(|c| {
            let peak = c.r.max(c.g).max(c.b);
            if peak == 0 {
                Color::TRANSPARENT
            } else {
                let full = |v: u8| (u32::from(v) * 255 / u32::from(peak)) as u8;
                Color::argb(peak, full(c.r), full(c.g), full(c.b))
            }
        })
        .collect()
}

/// A keyboard whose effects aren't played: its static colours, or the effect's colour everywhere.
fn likeness_colors(look: &LightLook, zones: usize) -> Vec<Color> {
    if look.brightness <= 0.0 {
        return vec![Color::TRANSPARENT; zones];
    }
    let alpha = intensity(look);
    if look.is_static {
        return (0..zones)
            .map(|i| match look.zones.get(i) {
                Some(&(true, color)) => color.with_alpha(alpha),
                _ => Color::TRANSPARENT,
            })
            .collect();
    }
    vec![look.effect_color.with_alpha(alpha); zones]
}

/// A likeness is never shown dimmer than a third, so its colour stays clear.
fn intensity(look: &LightLook) -> u8 {
    (255.0 * (0.35 + 0.65 * look.brightness)) as u8
}

/// Schedules a pending preview refresh after [`HARDWARE_DELAY`] if none is already armed, so continuous drags
/// throttle instead of postponing redraws indefinitely.
fn schedule_pending(pending_at: &mut Option<Instant>, now: Instant) {
    if pending_at.is_none() {
        *pending_at = Some(now + HARDWARE_DELAY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuous_changes_keep_existing_deadline_instead_of_starving_preview() {
        let t0 = Instant::now();
        let mut pending_at = None;
        schedule_pending(&mut pending_at, t0);
        let first_deadline = pending_at.expect("initial deadline armed");
        assert_eq!(first_deadline, t0 + HARDWARE_DELAY);

        // Rapid drag updates before the deadline must not push it forward.
        schedule_pending(&mut pending_at, t0 + Duration::from_millis(10));
        schedule_pending(&mut pending_at, t0 + Duration::from_millis(20));
        assert_eq!(pending_at, Some(first_deadline));

        // Once the preview flushes (`None`), the next change arms a fresh deadline.
        pending_at = None;
        let t1 = t0 + Duration::from_millis(35);
        schedule_pending(&mut pending_at, t1);
        assert_eq!(pending_at, Some(t1 + HARDWARE_DELAY));
    }
}
