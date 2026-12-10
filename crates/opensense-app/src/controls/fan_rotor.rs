//! A blower fan whose impeller spins at a speed derived from the RPM and smears as it speeds up, inside a ring that shows
//! the boost OpenSense adds on top of the firmware's speed (C#'s `FanRotor`). The spin runs on the compositor thread (a
//! composition visual showing the impeller's swap chain, turned by key-frame animations); the pictures only redraw when
//! the speed or boost changes. Nothing moves while the window is hidden or Windows' animation effects are off.

use std::cell::RefCell;
use std::f32::consts::{PI, TAU};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows_core::{HSTRING, IUnknown, Interface};
use windows_numerics::{Vector2, Vector3};
use windows_reactor::{
    Component, ComponentContext, ComponentTimer, CompositionHostEvent, ElementObservation, ElementRef, Grid, View,
    ViewContext, component,
};

use crate::controls::canvas::{Canvas, CanvasInput, Color, Drawing, Painter, Palette, Stroke, SurfaceCanvas};
use crate::winui::bindings::{AnimationIterationBehavior, CompositionBatchTypes, Compositor, SpriteVisual};

/// On-screen turns per real turn: a fan at 3,000 rpm really turns 50 times a second.
const VISUAL_SCALE: f64 = 0.022;
const MIN_TURNS_PER_SECOND: f64 = 0.15;
const FULL_SPEED_RPM: f64 = 5500.0;
const IMPELLER_SCALE: f64 = 0.76;
const SPIN_PROPERTY: &str = "RotationAngleInDegrees";
const RAMP_LENGTH: Duration = Duration::from_millis(800);
const BOOST_ANIMATION_LENGTH: Duration = Duration::from_millis(450);
const BOOST_FRAME: Duration = Duration::from_millis(16);

#[derive(Clone, PartialEq)]
pub struct FanRotorInput {
    pub rpm: i32,
    /// Boost over Auto in percent (100 = full speed); `None` or 0 for none.
    pub boost: Option<f64>,
    pub palette: Palette,
    /// Windows' animation effects are on and the window is on screen.
    pub animate: bool,
}

pub enum RotorMsg {
    BoostFrame,
}

pub struct FanRotor {
    rotor: Rc<RefCell<Rotor>>,
    host: ElementRef<Grid>,
    _host: ElementObservation,
    shown_boost: Option<f64>,
    boost_from: f64,
    boost_to: f64,
    boost_start: Instant,
    boost_timer: Option<ComponentTimer>,
}

impl Component for FanRotor {
    type Input = FanRotorInput;
    type Message = RotorMsg;

    fn create(input: &FanRotorInput, _: &ComponentContext<Self>) -> Self {
        let host = ElementRef::<Grid>::new();
        let rotor = Rc::new(RefCell::new(Rotor {
            host: host.clone(),
            compositor: None,
            visual: None,
            canvas: SurfaceCanvas::default(),
            size: (0.0, 0.0),
            scale: 1.0,
            impeller: Impeller::default(),
            palette: input.palette,
            animate: input.animate,
            rpm: input.rpm,
            from_speed: 0.0,
            to_speed: 0.0,
            ramp_start: None,
            generation: Arc::new(AtomicU64::new(0)),
            batch: None,
        }));
        rotor.borrow_mut().set_rpm(input.rpm);
        let weak = Rc::downgrade(&rotor);
        let observation = host.observe_composition_host(move |event| {
            if let Some(rotor) = weak.upgrade() {
                rotor.borrow_mut().on_host(event);
            }
        });
        Self {
            rotor,
            host,
            _host: observation,
            shown_boost: input.boost,
            boost_from: 0.0,
            boost_to: 0.0,
            boost_start: Instant::now(),
            boost_timer: None,
        }
    }

    fn input_changed(&mut self, input: &FanRotorInput, context: &ComponentContext<Self>) {
        let (animate_changed, rpm_changed, palette_changed) = {
            let rotor = self.rotor.borrow();
            (
                rotor.animate != input.animate,
                rotor.rpm != input.rpm,
                rotor.palette != input.palette,
            )
        };
        {
            let mut rotor = self.rotor.borrow_mut();
            if palette_changed {
                rotor.palette = input.palette;
                rotor.redraw();
            }
            if rpm_changed {
                rotor.set_rpm(input.rpm);
            }
            if animate_changed {
                rotor.animate = input.animate;
                let speed = turns_per_second(input.rpm);
                rotor.spin_to(speed, true);
            }
        }
        if animate_changed && !input.animate {
            self.boost_timer = None;
            self.shown_boost = input.boost;
        } else if self.boost_target() != input.boost {
            self.animate_boost(input, context);
        }
    }

    fn update(&mut self, _: RotorMsg, context: &ComponentContext<Self>) {
        let t = (self.boost_start.elapsed().as_secs_f64() / BOOST_ANIMATION_LENGTH.as_secs_f64()).min(1.0);
        self.shown_boost = Some(self.boost_from + (self.boost_to - self.boost_from) * (1.0 - (1.0 - t).powi(3)));
        self.boost_timer = (t < 1.0).then(|| context.set_timeout(BOOST_FRAME, RotorMsg::BoostFrame));
    }

    fn view(&self, input: &FanRotorInput, _: &mut ViewContext<Self>) -> View {
        let ring = CanvasInput::new(
            Ring {
                boost: self.shown_boost,
            },
            input.palette,
        );
        Grid::new()
            .children((
                component::<Canvas<Ring>>("ring", ring),
                Grid::new().element_ref(&self.host),
            ))
            .into()
    }
}

impl FanRotor {
    /// The boost the ring is showing or heading to.
    fn boost_target(&self) -> Option<f64> {
        if self.boost_timer.is_some() {
            Some(self.boost_to)
        } else {
            self.shown_boost
        }
    }

    fn animate_boost(&mut self, input: &FanRotorInput, context: &ComponentContext<Self>) {
        let (Some(to), Some(from)) = (input.boost, self.shown_boost) else {
            self.boost_timer = None;
            self.shown_boost = input.boost;
            return;
        };
        if !input.animate {
            self.boost_timer = None;
            self.shown_boost = input.boost;
            return;
        }
        self.boost_from = from;
        self.boost_to = to;
        self.boost_start = Instant::now();
        self.boost_timer = Some(context.set_timeout(BOOST_FRAME, RotorMsg::BoostFrame));
    }
}

fn turns_per_second(rpm: i32) -> f64 {
    if rpm <= 0 {
        0.0
    } else {
        MIN_TURNS_PER_SECOND.max(f64::from(rpm) / 60.0 * VISUAL_SCALE)
    }
}

/// The impeller's visual and its spin.
struct Rotor {
    host: ElementRef<Grid>,
    compositor: Option<Compositor>,
    visual: Option<SpriteVisual>,
    canvas: SurfaceCanvas,
    /// The host's size (DIPs) and scale.
    size: (f64, f64),
    scale: f64,
    impeller: Impeller,
    palette: Palette,
    animate: bool,
    rpm: i32,
    // The impeller eases from `from_speed` to `to_speed` (turns per second), starting at `ramp_start`.
    from_speed: f64,
    to_speed: f64,
    ramp_start: Option<Instant>,
    generation: Arc<AtomicU64>,
    batch: Option<windows_core::EventRevoker>,
}

impl Rotor {
    fn on_host(&mut self, event: CompositionHostEvent) {
        match event {
            CompositionHostEvent::Ready {
                compositor,
                width,
                height,
                scale,
            } => {
                let Ok(compositor) = compositor.cast::<Compositor>() else {
                    return;
                };
                let visual = match compositor.CreateSpriteVisual() {
                    Ok(visual) => visual,
                    Err(error) => {
                        log::warn!("Could not create the fan's visual: {error}");
                        return;
                    }
                };
                if let Ok(unknown) = visual.cast::<IUnknown>() {
                    _ = self.host.request_set_child_visual(Some(unknown), |_| {});
                }
                self.compositor = Some(compositor);
                self.visual = Some(visual);
                self.size = (width, height);
                self.scale = scale;
                self.redraw();
                let speed = turns_per_second(self.rpm);
                self.spin_to(speed, true);
            }
            CompositionHostEvent::Metrics { width, height, scale } => {
                if (width, height, scale) != (self.size.0, self.size.1, self.scale) {
                    self.size = (width, height);
                    self.scale = scale;
                    self.redraw();
                }
            }
        }
    }

    fn set_rpm(&mut self, rpm: i32) {
        self.rpm = rpm;
        let speed = turns_per_second(rpm);
        if self
            .impeller
            .set_speed(speed, (f64::from(rpm) / FULL_SPEED_RPM).clamp(0.0, 1.0))
        {
            self.redraw();
        }
        self.spin_to(speed, false);
    }

    /// Draws the impeller and lays its visual out: a square of the host's smaller side × 0.76, centred, turning about
    /// its middle.
    fn redraw(&mut self) {
        let Some(visual) = &self.visual else { return };
        let diameter = self.size.0.min(self.size.1) * IMPELLER_SCALE;
        if diameter <= 0.0 {
            return;
        }
        let (impeller, palette) = (self.impeller, self.palette);
        let draw = |painter: &mut Painter, width: f32, height: f32| impeller.draw(painter, width, height, &palette);
        self.canvas.draw(visual, diameter, diameter, self.scale, &draw);
        // The drawing sized the visual to its whole pixels.
        let side = visual.Size().map_or(diameter as f32, |size| size.x);
        _ = visual.SetOffset(Vector3 {
            x: ((self.size.0 - f64::from(side)) / 2.0) as f32,
            y: ((self.size.1 - f64::from(side)) / 2.0) as f32,
            z: 0.0,
        });
        _ = visual.SetCenterPoint(Vector3 {
            x: side / 2.0,
            y: side / 2.0,
            z: 0.0,
        });
        if crate::localization::is_right_to_left() {
            // The canvas's mirror (see SurfaceCanvas::draw) comes before the turn, so the window's mirroring turns it
            // round: about −z it goes clockwise on screen, as in a left-to-right window.
            _ = visual.SetRotationAxis(Vector3 {
                x: 0.0,
                y: 0.0,
                z: -1.0,
            });
        }
    }

    /// Eases the spin to a new speed. The ramp is a cubic Bézier over linear time whose end slopes equal the old and new
    /// speeds, so the impeller neither jumps nor changes speed abruptly.
    fn spin_to(&mut self, target: f64, force: bool) {
        let Some(visual) = self.visual.clone().filter(|_| self.animate) else {
            if force {
                // A ramp under way must not go on to cruise.
                self.generation.fetch_add(1, Ordering::Relaxed);
                self.batch = None;
                if let Some(visual) = &self.visual {
                    _ = visual.StopAnimation(&HSTRING::from(SPIN_PROPERTY));
                }
            }
            self.from_speed = target;
            self.to_speed = target;
            return;
        };
        if !force && (target - self.to_speed).abs() < 0.005 {
            return;
        }
        let now = Instant::now();
        let current = self.current_speed(now);
        self.from_speed = current;
        self.to_speed = target;
        self.ramp_start = Some(now);
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.batch = None;
        if let Err(error) = self.start_ramp(&visual, current, target, generation) {
            log::warn!("Could not spin the fan: {error}");
        }
    }

    fn start_ramp(
        &mut self,
        visual: &SpriteVisual,
        current: f64,
        target: f64,
        generation: u64,
    ) -> windows_core::Result<()> {
        let property = HSTRING::from(SPIN_PROPERTY);
        let sum = current + target;
        if sum <= 0.0 {
            return visual.StopAnimation(&property);
        }
        let Some(compositor) = &self.compositor else {
            return Ok(());
        };
        let degrees = sum / 2.0 * RAMP_LENGTH.as_secs_f64() * 360.0;
        let easing = compositor.CreateCubicBezierEasingFunction(
            Vector2 {
                x: 1.0 / 3.0,
                y: (2.0 * current / (3.0 * sum)) as f32,
            },
            Vector2 {
                x: 2.0 / 3.0,
                y: (1.0 - 2.0 * target / (3.0 * sum)) as f32,
            },
        )?;
        let ramp = compositor.CreateScalarKeyFrameAnimation()?;
        ramp.InsertExpressionKeyFrame(0.0, &HSTRING::from("Mod(this.StartingValue, 360)"))?;
        ramp.InsertExpressionKeyFrameWithEasingFunction(
            1.0,
            &HSTRING::from(format!("Mod(this.StartingValue, 360) + {}", decimals(degrees))),
            &easing,
        )?;
        ramp.SetDuration(time_span(RAMP_LENGTH))?;

        let batch = compositor.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        visual.StartAnimation(&property, &ramp)?;
        batch.End()?;
        // The batch completes on the UI thread, where the compositor lives.
        let generations = Arc::clone(&self.generation);
        let cruising = visual.clone();
        self.batch = Some(batch.Completed(move |_, _| {
            if generations.load(Ordering::Relaxed) == generation {
                cruise(&cruising, target);
            }
        })?);
        Ok(())
    }

    /// The speed the impeller is turning at now, following the eased ramp in [`Self::spin_to`].
    fn current_speed(&self, now: Instant) -> f64 {
        let Some(start) = self.ramp_start else {
            return self.to_speed;
        };
        let t = now.duration_since(start).as_secs_f64() / RAMP_LENGTH.as_secs_f64();
        let sum = self.from_speed + self.to_speed;
        if t >= 1.0 || sum <= 0.0 {
            return self.to_speed;
        }
        let y1 = 2.0 * self.from_speed / (3.0 * sum);
        let y2 = 1.0 - 2.0 * self.to_speed / (3.0 * sum);
        let slope = 3.0 * (1.0 - t) * (1.0 - t) * y1 + 6.0 * (1.0 - t) * t * (y2 - y1) + 3.0 * t * t * (1.0 - y2);
        slope * sum / 2.0
    }
}

fn cruise(visual: &SpriteVisual, speed: f64) {
    if speed <= 0.0 {
        return; // the ramp has come to rest and keeps its final angle
    }
    let run = || -> windows_core::Result<()> {
        let compositor = visual.Compositor()?;
        let looped = compositor.CreateScalarKeyFrameAnimation()?;
        looped.InsertExpressionKeyFrame(0.0, &HSTRING::from("Mod(this.StartingValue, 360)"))?;
        looped.InsertExpressionKeyFrameWithEasingFunction(
            1.0,
            &HSTRING::from("Mod(this.StartingValue, 360) + 360"),
            &compositor.CreateLinearEasingFunction()?,
        )?;
        looped.SetDuration(time_span(Duration::from_secs_f64(1.0 / speed)))?;
        looped.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
        visual.StartAnimation(&HSTRING::from(SPIN_PROPERTY), &looped)
    };
    if let Err(error) = run() {
        log::warn!("Could not spin the fan: {error}");
    }
}

/// .NET's `{0:0.###}` (invariant): up to three decimals, no trailing zeros.
fn decimals(value: f64) -> String {
    let text = format!("{value:.3}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn time_span(duration: Duration) -> windows_time::TimeSpan {
    windows_time::TimeSpan {
        duration: (duration.as_nanos() / 100) as i64,
    }
}

/// The ring around the impeller: a track, a fine inner circle, and the boost as an arc from the top, clockwise.
#[derive(Clone, PartialEq)]
struct Ring {
    boost: Option<f64>,
}

impl Drawing for Ring {
    fn draw(&self, painter: &mut Painter, width: f32, height: f32, palette: &Palette) {
        let diameter = width.min(height);
        let stroke = (diameter * 0.025).max(3.0);
        let radius = diameter / 2.0 - stroke;
        let (cx, cy) = (width / 2.0, height / 2.0);

        painter.stroke_circle(cx, cy, radius, palette.track(), stroke);
        painter.stroke_circle(cx, cy, radius - stroke * 2.5, palette.grid_line(), 1.0);

        let Some(boost) = self.boost.filter(|b| *b > 0.0) else {
            return;
        };
        let fraction = (boost / 100.0).clamp(0.0, 1.0) as f32;
        if fraction >= 0.999 {
            painter.stroke_circle(cx, cy, radius, palette.accent, stroke);
            return;
        }
        let sweep = TAU * fraction;
        let end = -PI / 2.0 + sweep;
        let arc = painter
            .path()
            .begin(cx, cy - radius, false)
            .arc_to(
                cx + radius * end.cos(),
                cy + radius * end.sin(),
                radius,
                true,
                sweep > PI,
            )
            .end(false)
            .build();
        painter.stroke_path(&arc, palette.accent, stroke, Stroke::RoundCaps);
    }
}

/// The spinning part: curved blades around an accent hub, drawn once per speed.
#[derive(Clone, Copy, Default, PartialEq)]
struct Impeller {
    smear: f32,
    level: f32,
}

const BLADES: usize = 9;
const SWEEP: f32 = 0.6;
const THICKNESS: f32 = 0.13;

impl Impeller {
    /// Faster fans smear their blades further (motion blur) and fill in more of the disc. True when that changes the
    /// picture.
    fn set_speed(&mut self, turns_per_second: f64, level: f64) -> bool {
        let smear =
            (std::f64::consts::TAU / BLADES as f64 * 0.45).min(turns_per_second * std::f64::consts::TAU * 0.025) as f32;
        if (smear - self.smear).abs() < 0.005 && (level - f64::from(self.level)).abs() < 0.01 {
            return false;
        }
        self.smear = smear;
        self.level = level as f32;
        true
    }

    fn draw(&self, painter: &mut Painter, width: f32, height: f32, palette: &Palette) {
        let radius = width.min(height) / 2.0;
        let center = (width / 2.0, height / 2.0);
        let hub = radius * 0.36;

        if self.level > 0.0 {
            painter.fill_circle(
                center.0,
                center.1,
                radius,
                with_opacity(palette.text_primary(), (self.level * 0.08).min(0.07)),
            );
        }
        // Trailing copies behind the direction of travel (clockwise) make the motion blur.
        let copies = if self.smear > 0.03 {
            4.min((self.smear / 0.05).ceil() as usize + 1)
        } else {
            1
        };
        for k in 0..copies {
            let offset = if copies == 1 {
                0.0
            } else {
                -self.smear * k as f32 / (copies - 1) as f32
            };
            let blades = blades(painter, center, hub * 0.96, radius, offset);
            let opacity = if k == 0 { 0.85 } else { 0.5 / copies as f32 };
            painter.fill_path(&blades, with_opacity(palette.text_secondary(), opacity));
        }
        painter.fill_circle(center.0, center.1, hub, palette.surface());
        painter.stroke_circle(center.0, center.1, hub, palette.text_tertiary(), 1.0);
        painter.fill_circle(center.0, center.1, hub * 0.52, palette.accent);
    }
}

fn blades(painter: &Painter, center: (f32, f32), inner: f32, outer: f32, offset: f32) -> crate::controls::canvas::Path {
    let at = |radius: f32, angle: f32| (center.0 + radius * angle.cos(), center.1 + radius * angle.sin());
    let mut builder = painter.path();
    for i in 0..BLADES {
        let a = offset + i as f32 * TAU / BLADES as f32;
        let start = at(inner, a);
        builder = builder
            .begin(start.0, start.1, true)
            .quad_to(at((inner + outer) * 0.52, a + SWEEP * 0.22), at(outer, a + SWEEP));
        let tip = at(outer, a + SWEEP + THICKNESS);
        builder = builder
            .line_to(tip.0, tip.1)
            .quad_to(
                at((inner + outer) * 0.5, a + SWEEP * 0.22 + THICKNESS * 1.4),
                at(inner, a + THICKNESS),
            )
            .end(true);
    }
    builder.build()
}

fn with_opacity(color: Color, opacity: f32) -> Color {
    color.with_alpha((f32::from(color.a) * opacity) as u8)
}
