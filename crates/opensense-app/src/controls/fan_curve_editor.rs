//! Interactive temperature → fan boost curve (C#'s `FanCurveEditor`). Drag points, double-click to add, right-click to
//! remove, arrow keys to nudge the selected point (Shift for bigger temperature steps), Tab to go to the next point.
//! Boosts snap to the firmware's steps ([`fan_speed::STEP`] %).
//!
//! Pointer input is hit-tested synchronously against the points as drawn (routed handlers), so a press on a point
//! stops there and a press anywhere else (here or elsewhere on the page, [`page_press_handler`]) deselects. Dragging
//! redraws the editor's own surface without going through the app; the curve goes to the app when a change is done
//! (release, key, add, remove).

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use opensense_contract::control::{CurvePoint, FanCurve, fan_speed};
use windows::Win32::Graphics::DirectWrite::{DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_TRAILING};
use windows_core::{IUnknown, Interface};
use windows_reactor::{
    Border, Callback, Component, ComponentContext, CompositionHostEvent, ElementObservation, ElementRef,
    FocusEventInfo, Grid, InputModifiers, InputSystemCursorShape, KeyEventInfo, LocalSender, PointerCallback,
    PointerEventInfo, RoutedCallback, View, ViewContext, VirtualKey,
};

use crate::controls::canvas::{Color, Painter, Palette, Stroke, SurfaceCanvas, TextStyle};
use crate::format::{self, temperature_scale};
use crate::localization as l10n;
use crate::winui::bindings::{Compositor, SpriteVisual};

const PAD_LEFT: f64 = 44.0;
const PAD_RIGHT: f64 = 18.0;
const PAD_TOP: f64 = 14.0;
const PAD_BOTTOM: f64 = 30.0;
const HIT_RADIUS: f64 = 14.0;
const MIN_POINTS: usize = 2;
const LABEL_FONT: &str = "Segoe UI Variable Text";
const LABEL_SIZE: f32 = 11.0;

/// Fits a label of `measured` width centred on `anchor` inside the plot, narrowing it to the plot where translated text
/// is wider (C#'s `CurveLabelPlacement`). Returns its left edge and width.
pub fn fit_label(anchor: f32, measured: f32, plot_left: f32, plot_width: f32) -> (f32, f32) {
    let width = measured.max(0.0).min(plot_width.max(0.0));
    (
        ((anchor - width / 2.0).clamp(plot_left, plot_left + (plot_width - width).max(0.0))),
        width,
    )
}

#[derive(Clone)]
pub struct CurveEditorInput {
    pub curve: FanCurve,
    /// The source temperature now (°C); NaN hides the live marker.
    pub live_temperature: f64,
    /// The boost the fan is getting (%); NaN: the curve's own at the live temperature.
    pub live_percent: f64,
    pub fahrenheit: bool,
    pub palette: Palette,
    /// A change the user made, done.
    pub on_change: Callback<FanCurve>,
}

impl PartialEq for CurveEditorInput {
    fn eq(&self, other: &Self) -> bool {
        self.curve == other.curve
            && self.live_temperature.to_bits() == other.live_temperature.to_bits()
            && self.live_percent.to_bits() == other.live_percent.to_bits()
            && self.fahrenheit == other.fahrenheit
            && self.palette == other.palette
            && self.on_change == other.on_change
    }
}

pub enum EditorMsg {
    /// The pointer went onto or off a point: the cursor changes.
    Hover,
}

pub struct FanCurveEditor {
    editor: Rc<RefCell<Editor>>,
    host: ElementRef<Grid>,
    _host: ElementObservation,
    handlers: Handlers,
}

/// Made once, so the element's handlers stay the same between views.
struct Handlers {
    pressed: PointerCallback,
    moved: PointerCallback,
    released: PointerCallback,
    exited: PointerCallback,
    capture_lost: Callback<()>,
    double_tapped: Callback<()>,
    key_down: RoutedCallback<KeyEventInfo>,
    lost_focus: Callback<FocusEventInfo>,
}

struct Editor {
    points: Vec<CurvePoint>,
    dragging: Option<usize>,
    hover: Option<usize>,
    selected: Option<usize>,
    live_temperature: f64,
    live_percent: f64,
    fahrenheit: bool,
    palette: Palette,
    on_change: Callback<FanCurve>,
    /// The element's size (DIPs) and scale.
    size: (f64, f64),
    scale: f64,
    visual: Option<SpriteVisual>,
    surface: SurfaceCanvas,
    /// Where the last press was, in the picture: a double tap adds its point there.
    last_press: (f64, f64),
    /// The point a right press was on: released on it, it goes.
    right_press: Option<usize>,
}

thread_local! {
    /// The editors on screen, for a press elsewhere to deselect.
    static EDITORS: RefCell<Vec<Weak<RefCell<Editor>>>> = const { RefCell::new(Vec::new()) };
    static PAGE_PRESS: PointerCallback = PointerCallback::Routed(RoutedCallback::new(|_| {
        deselect_all(None);
        false
    }));
}

/// For the page around editors: a press that no editor took deselects their points (the C# editor listened on the
/// whole window, handled presses too).
pub fn page_press_handler() -> PointerCallback {
    PAGE_PRESS.with(Clone::clone)
}

/// Deselects every editor's point but `except`'s.
fn deselect_all(except: Option<&Rc<RefCell<Editor>>>) {
    let editors: Vec<Rc<RefCell<Editor>>> = EDITORS.with(|editors| {
        let mut editors = editors.borrow_mut();
        editors.retain(|editor| editor.strong_count() > 0);
        editors.iter().filter_map(Weak::upgrade).collect()
    });
    for editor in editors {
        if except.is_some_and(|except| Rc::ptr_eq(except, &editor)) {
            continue;
        }
        // An editor busy with its own event is the one pressed.
        if let Ok(mut editor) = editor.try_borrow_mut() {
            editor.deselect();
        }
    }
}

impl Component for FanCurveEditor {
    type Input = CurveEditorInput;
    type Message = EditorMsg;

    fn create(input: &CurveEditorInput, context: &ComponentContext<Self>) -> Self {
        let editor = Rc::new(RefCell::new(Editor {
            points: input.curve.points().to_vec(),
            dragging: None,
            hover: None,
            selected: None,
            live_temperature: input.live_temperature,
            live_percent: input.live_percent,
            fahrenheit: input.fahrenheit,
            palette: input.palette,
            on_change: input.on_change.clone(),
            size: (0.0, 0.0),
            scale: 1.0,
            visual: None,
            surface: SurfaceCanvas::default(),
            last_press: (0.0, 0.0),
            right_press: None,
        }));
        EDITORS.with(|editors| editors.borrow_mut().push(Rc::downgrade(&editor)));

        let host = ElementRef::<Grid>::new();
        let weak = Rc::downgrade(&editor);
        let reference = host.clone();
        let observation = host.observe_composition_host(move |event| {
            let Some(editor) = weak.upgrade() else { return };
            let mut editor = editor.borrow_mut();
            match event {
                CompositionHostEvent::Ready {
                    compositor,
                    width,
                    height,
                    scale,
                } => {
                    match compositor
                        .cast::<Compositor>()
                        .and_then(|compositor| compositor.CreateSpriteVisual())
                    {
                        Ok(visual) => {
                            if let Ok(unknown) = visual.cast::<IUnknown>() {
                                _ = reference.request_set_child_visual(Some(unknown), |_| {});
                            }
                            editor.visual = Some(visual);
                        }
                        Err(error) => log::warn!("Could not create the curve editor's visual: {error}"),
                    }
                    editor.size = (width, height);
                    editor.scale = scale;
                    editor.redraw();
                }
                CompositionHostEvent::Metrics { width, height, scale } => {
                    if (width, height, scale) != (editor.size.0, editor.size.1, editor.scale) {
                        editor.size = (width, height);
                        editor.scale = scale;
                        editor.redraw();
                    }
                }
            }
        });
        let handlers = Handlers::new(&editor, context.sender());
        Self {
            editor,
            host,
            _host: observation,
            handlers,
        }
    }

    fn input_changed(&mut self, input: &CurveEditorInput, _: &ComponentContext<Self>) {
        let mut editor = self.editor.borrow_mut();
        let mut changed = false;
        // A drag keeps its own points until it is done.
        if editor.dragging.is_none() && editor.points != input.curve.points() {
            editor.points = input.curve.points().to_vec();
            editor.selected = editor.selected.filter(|&i| i < editor.points.len());
            editor.hover = None;
            changed = true;
        }
        if editor.live_temperature.to_bits() != input.live_temperature.to_bits()
            || editor.live_percent.to_bits() != input.live_percent.to_bits()
            || editor.fahrenheit != input.fahrenheit
            || editor.palette != input.palette
        {
            editor.live_temperature = input.live_temperature;
            editor.live_percent = input.live_percent;
            editor.fahrenheit = input.fahrenheit;
            editor.palette = input.palette;
            changed = true;
        }
        editor.on_change = input.on_change.clone();
        if changed {
            editor.redraw();
        }
    }

    fn update(&mut self, _: EditorMsg, _: &ComponentContext<Self>) {}

    fn view(&self, _: &CurveEditorInput, _: &mut ViewContext<Self>) -> View {
        let hovering = self.editor.borrow().hover.is_some();
        let handlers = &self.handlers;
        Border::new()
            // Hit-testable where nothing is drawn too.
            .background(windows_reactor::Color::argb(0, 0, 0, 0))
            .is_tab_stop(true)
            .focus_on_pointer_release(true)
            .capture_pointer_on_press(true)
            .pointer_cursor(if hovering {
                InputSystemCursorShape::SizeAll
            } else {
                InputSystemCursorShape::Arrow
            })
            .on_pointer_pressed(handlers.pressed.clone())
            .on_pointer_moved(handlers.moved.clone())
            .on_pointer_released(handlers.released.clone())
            .on_pointer_exited(handlers.exited.clone())
            .on_pointer_capture_lost(handlers.capture_lost.clone())
            .on_double_tapped(handlers.double_tapped.clone())
            .on_preview_key_down(handlers.key_down.clone())
            .on_lost_focus(handlers.lost_focus.clone())
            .content(Grid::new().element_ref(&self.host))
            .into()
    }
}

impl Handlers {
    fn new(editor: &Rc<RefCell<Editor>>, sender: LocalSender<EditorMsg>) -> Self {
        let weak = Rc::downgrade(editor);
        let with = move |f: &dyn Fn(&Rc<RefCell<Editor>>) -> bool| weak.upgrade().is_some_and(|editor| f(&editor));
        let with = Rc::new(with);

        let pressed = {
            let with = Rc::clone(&with);
            RoutedCallback::new(move |info: PointerEventInfo| {
                with(&|rc| {
                    deselect_all(Some(rc));
                    let mut editor = rc.borrow_mut();
                    let position = editor.position(&info);
                    editor.last_press = position;
                    let hit = editor.hit_test(position);
                    if info.is_right_button_pressed {
                        editor.right_press = hit;
                        return hit.is_some();
                    }
                    let Some(hit) = hit else {
                        editor.deselect();
                        return false;
                    };
                    editor.dragging = Some(hit);
                    editor.selected = Some(hit);
                    editor.redraw();
                    true
                })
            })
        };
        let moved = {
            let with = Rc::clone(&with);
            let sender = sender.clone();
            RoutedCallback::new(move |info: PointerEventInfo| {
                with(&|rc| {
                    let mut editor = rc.borrow_mut();
                    let position = editor.position(&info);
                    if let Some(index) = editor.dragging {
                        let plot = Plot::of(editor.size);
                        editor.move_point(
                            index,
                            plot.temperature_at(position.0),
                            plot.percent_at(position.1),
                            false,
                        );
                        return true;
                    }
                    let hover = editor.hit_test(position);
                    if hover != editor.hover {
                        let cursor = hover.is_some() != editor.hover.is_some();
                        editor.hover = hover;
                        editor.redraw();
                        if cursor {
                            let _ = sender.send(EditorMsg::Hover);
                        }
                    }
                    false
                })
            })
        };
        let released = {
            let with = Rc::clone(&with);
            RoutedCallback::new(move |info: PointerEventInfo| {
                with(&|rc| {
                    let mut editor = rc.borrow_mut();
                    if let Some(pressed) = editor.right_press.take() {
                        let position = editor.position(&info);
                        if editor.hit_test(position) == Some(pressed) && editor.points.len() > MIN_POINTS {
                            editor.points.remove(pressed);
                            editor.selected = None;
                            editor.hover = None;
                            editor.commit();
                        }
                        return true;
                    }
                    editor.end_drag()
                })
            })
        };
        let exited = {
            let with = Rc::clone(&with);
            let sender = sender.clone();
            Callback::new(move |_: PointerEventInfo| {
                with(&|rc| {
                    let mut editor = rc.borrow_mut();
                    if editor.dragging.is_none() && editor.hover.is_some() {
                        editor.hover = None;
                        editor.redraw();
                        let _ = sender.send(EditorMsg::Hover);
                    }
                    false
                });
            })
        };
        let capture_lost = {
            let with = Rc::clone(&with);
            Callback::new(move |()| {
                with(&|rc| rc.borrow_mut().end_drag());
            })
        };
        let double_tapped = {
            let with = Rc::clone(&with);
            Callback::new(move |()| {
                with(&|rc| {
                    rc.borrow_mut().add_point();
                    false
                });
            })
        };
        let key_down = {
            let with = Rc::clone(&with);
            RoutedCallback::new(move |info: KeyEventInfo| with(&|rc| rc.borrow_mut().key_down(&info)))
        };
        let lost_focus = Callback::new(move |_: FocusEventInfo| {
            with(&|rc| {
                rc.borrow_mut().deselect();
                false
            });
        });
        Self {
            pressed: PointerCallback::Routed(pressed),
            moved: PointerCallback::Routed(moved),
            released: PointerCallback::Routed(released),
            exited: PointerCallback::Queued(exited),
            capture_lost,
            double_tapped,
            key_down,
            lost_focus,
        }
    }
}

/// The plot inside the padding, in DIPs.
#[derive(Clone, Copy)]
struct Plot {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Plot {
    fn of((width, height): (f64, f64)) -> Self {
        Self {
            x: PAD_LEFT,
            y: PAD_TOP,
            width: (width - PAD_LEFT - PAD_RIGHT).max(1.0),
            height: (height - PAD_TOP - PAD_BOTTOM).max(1.0),
        }
    }

    fn right(&self) -> f64 {
        self.x + self.width
    }

    fn bottom(&self) -> f64 {
        self.y + self.height
    }

    fn x_of(&self, celsius: f64) -> f64 {
        let span = f64::from(FanCurve::MAX_TEMPERATURE - FanCurve::MIN_TEMPERATURE);
        self.x + (celsius - f64::from(FanCurve::MIN_TEMPERATURE)) / span * self.width
    }

    fn y_of(&self, percent: f64) -> f64 {
        self.y + self.height - percent / 100.0 * self.height
    }

    fn temperature_at(&self, x: f64) -> f64 {
        let span = f64::from(FanCurve::MAX_TEMPERATURE - FanCurve::MIN_TEMPERATURE);
        f64::from(FanCurve::MIN_TEMPERATURE) + (x - self.x) / self.width * span
    }

    fn percent_at(&self, y: f64) -> f64 {
        (self.y + self.height - y) / self.height * 100.0
    }

    fn point(&self, point: CurvePoint) -> (f64, f64) {
        (
            self.x_of(f64::from(point.temperature)),
            self.y_of(f64::from(point.percent)),
        )
    }
}

impl Editor {
    /// A pointer position in the picture, which stays left to right in a right-to-left window.
    fn position(&self, info: &PointerEventInfo) -> (f64, f64) {
        let x = if l10n::is_right_to_left() {
            self.size.0 - info.x
        } else {
            info.x
        };
        (x, info.y)
    }

    fn hit_test(&self, (x, y): (f64, f64)) -> Option<usize> {
        let plot = Plot::of(self.size);
        self.points.iter().position(|&point| {
            let (px, py) = plot.point(point);
            (x - px).powi(2) + (y - py).powi(2) <= HIT_RADIUS * HIT_RADIUS
        })
    }

    fn deselect(&mut self) {
        if self.selected.is_some() && self.dragging.is_none() {
            self.selected = None;
            self.redraw();
        }
    }

    /// Ends a drag; true when there was one.
    fn end_drag(&mut self) -> bool {
        if self.dragging.take().is_none() {
            return false;
        }
        self.commit();
        true
    }

    fn add_point(&mut self) {
        if self.points.len() >= FanCurve::MAX_POINTS || self.hit_test(self.last_press).is_some() {
            return;
        }
        let plot = Plot::of(self.size);
        let temperature = plot
            .temperature_at(self.last_press.0)
            .clamp(
                f64::from(FanCurve::MIN_TEMPERATURE),
                f64::from(FanCurve::MAX_TEMPERATURE),
            )
            .round_ties_even() as i32;
        if self.points.iter().any(|p| p.temperature == temperature) {
            return;
        }
        let percent = fan_speed::nearest(plot.percent_at(self.last_press.1).round_ties_even() as i32);
        let at = self
            .points
            .iter()
            .position(|p| p.temperature > temperature)
            .unwrap_or(self.points.len());
        self.points.insert(at, CurvePoint::new(temperature, percent));
        self.selected = Some(at);
        self.commit();
    }

    /// Arrow keys move the selected point (with none, Left and Right select the last or first); Tab goes to the next.
    fn key_down(&mut self, info: &KeyEventInfo) -> bool {
        let count = self.points.len();
        let Some(index) = self.selected.filter(|&i| i < count) else {
            if (info.key == VirtualKey::LEFT || info.key == VirtualKey::RIGHT) && count > 0 {
                self.selected = Some(if info.key == VirtualKey::LEFT { count - 1 } else { 0 });
                self.redraw();
                return true;
            }
            return false;
        };
        let step = if info.modifiers.contains(InputModifiers::SHIFT) {
            5
        } else {
            1
        };
        let point = self.points[index];
        let (temperature, percent) = (f64::from(point.temperature), f64::from(point.percent));
        let speed_step = f64::from(fan_speed::STEP);
        match info.key {
            VirtualKey::LEFT => self.move_point(index, temperature - f64::from(step), percent, true),
            VirtualKey::RIGHT => self.move_point(index, temperature + f64::from(step), percent, true),
            VirtualKey::UP => self.move_point(index, temperature, percent + speed_step, true),
            VirtualKey::DOWN => self.move_point(index, temperature, percent - speed_step, true),
            VirtualKey::TAB if count > 1 => {
                self.selected = Some((index + 1) % count);
                self.redraw();
            }
            _ => return false,
        }
        true
    }

    /// Moves a point, keeping it between its neighbours (1 °C apart) and inside the chart, on a boost the firmware does.
    fn move_point(&mut self, index: usize, temperature: f64, percent: f64, commit: bool) {
        let low = if index > 0 {
            self.points[index - 1].temperature + 1
        } else {
            FanCurve::MIN_TEMPERATURE
        };
        let high = if index + 1 < self.points.len() {
            self.points[index + 1].temperature - 1
        } else {
            FanCurve::MAX_TEMPERATURE
        };
        let temperature = temperature
            .clamp(f64::from(low), f64::from(high.max(low)))
            .round_ties_even() as i32;
        let percent = fan_speed::nearest(percent.clamp(0.0, 100.0).round_ties_even() as i32);
        self.points[index] = CurvePoint::new(temperature, percent);
        if commit {
            self.commit();
        } else {
            self.redraw();
        }
    }

    fn commit(&mut self) {
        self.on_change.call(FanCurve::new(self.points.iter().copied()));
        self.redraw();
    }

    fn redraw(&mut self) {
        let Some(visual) = self.visual.clone() else { return };
        let picture = Picture {
            points: &self.points,
            dragging: self.dragging,
            hover: self.hover,
            selected: self.selected,
            live_temperature: self.live_temperature,
            live_percent: self.live_percent,
            fahrenheit: self.fahrenheit,
            palette: &self.palette,
        };
        let draw = |painter: &mut Painter, width: f32, height: f32| picture.draw(painter, width, height);
        self.surface.draw(&visual, self.size.0, self.size.1, self.scale, &draw);
    }
}

/// What the editor shows.
struct Picture<'a> {
    points: &'a [CurvePoint],
    dragging: Option<usize>,
    hover: Option<usize>,
    selected: Option<usize>,
    live_temperature: f64,
    live_percent: f64,
    fahrenheit: bool,
    palette: &'a Palette,
}

impl Picture<'_> {
    fn draw(&self, painter: &mut Painter, width: f32, height: f32) {
        let plot = Plot::of((f64::from(width), f64::from(height)));
        let palette = self.palette;
        let label = TextStyle {
            family: LABEL_FONT,
            size: LABEL_SIZE,
            ..Default::default()
        };
        let right_labels = TextStyle {
            alignment: DWRITE_TEXT_ALIGNMENT_TRAILING,
            ..label
        };
        let centred = TextStyle {
            alignment: DWRITE_TEXT_ALIGNMENT_CENTER,
            ..label
        };

        // Grid and axis labels.
        let (left, top, right, bottom) = (plot.x as f32, plot.y as f32, plot.right() as f32, plot.bottom() as f32);
        for percent in (0..=100).step_by(20) {
            let y = plot.y_of(f64::from(percent)) as f32;
            painter.line(left, y, right, y, palette.grid_line(), 1.0);
            painter.text(
                &format::percent(Some(f64::from(percent))),
                left - 8.0,
                y - 8.0,
                &right_labels,
                palette.text_tertiary(),
            );
        }
        let label_every = if plot.width > 420.0 { 10 } else { 20 };
        for temperature in (FanCurve::MIN_TEMPERATURE..=FanCurve::MAX_TEMPERATURE).step_by(10) {
            let x = plot.x_of(f64::from(temperature)) as f32;
            painter.line(x, top, x, bottom, palette.grid_line(), 1.0);
            if (temperature - FanCurve::MIN_TEMPERATURE) % label_every == 0 {
                let shown = format::to_display(f64::from(temperature), self.fahrenheit).round() as i64;
                painter.text(
                    &format!("{}°", format::integer(shown)),
                    x,
                    bottom + 8.0,
                    &centred,
                    palette.text_tertiary(),
                );
            }
        }

        let (Some(first), Some(last)) = (self.points.first(), self.points.last()) else {
            return;
        };

        // The curve, flat beyond its first and last point.
        let first_y = plot.y_of(f64::from(first.percent)) as f32;
        let last_y = plot.y_of(f64::from(last.percent)) as f32;
        let mut line = painter.path().begin(left, first_y, false);
        let mut area = painter.path().begin(left, bottom, true).line_to(left, first_y);
        for &point in self.points {
            let (x, y) = plot.point(point);
            line = line.line_to(x as f32, y as f32);
            area = area.line_to(x as f32, y as f32);
        }
        let line = line.line_to(right, last_y).end(false).build();
        let area = area.line_to(right, last_y).line_to(right, bottom).end(true).build();
        let fill = painter.linear_gradient(
            &[
                (0.0, palette.accent.with_alpha(0x50)),
                (1.0, palette.accent.with_alpha(0x04)),
            ],
            (0.0, top),
            (0.0, bottom),
        );
        painter.fill_path_with(&area, &fill);
        painter.stroke_path(&line, palette.accent, 2.5, Stroke::RoundJoin);

        self.draw_live_marker(painter, plot, &label);

        // Points.
        for (i, &point) in self.points.iter().enumerate() {
            let (x, y) = plot.point(point);
            let active = Some(i) == self.dragging || Some(i) == self.hover || Some(i) == self.selected;
            let radius = if active { 7.5 } else { 6.0 };
            painter.fill_circle(
                x as f32,
                y as f32,
                radius,
                if active { palette.accent } else { palette.surface() },
            );
            painter.stroke_circle(x as f32, y as f32, radius, palette.accent, 2.5);
        }

        // The value while dragging, or the selected point's.
        if let Some(point) = self.dragging.or(self.selected).and_then(|i| self.points.get(i)) {
            let (x, y) = plot.point(*point);
            let text = format!(
                "{} · {}",
                format::temperature_with_unit(f64::from(point.temperature), self.fahrenheit),
                format::percent(Some(f64::from(point.percent)))
            );
            draw_tag(
                painter,
                &label,
                (x as f32, y as f32 - 26.0),
                &text,
                plot,
                palette.accent,
                palette,
            );
        }
    }

    fn draw_live_marker(&self, painter: &mut Painter, plot: Plot, label: &TextStyle) {
        if self.live_temperature.is_nan() {
            return;
        }
        let temperature = self.live_temperature.clamp(
            f64::from(FanCurve::MIN_TEMPERATURE),
            f64::from(FanCurve::MAX_TEMPERATURE),
        );
        let percent = if self.live_percent.is_nan() {
            f64::from(fan_speed::nearest(
                FanCurve::new(self.points.iter().copied()).evaluate(temperature),
            ))
        } else {
            self.live_percent
        };
        let (x, y) = (plot.x_of(temperature) as f32, plot.y_of(percent) as f32);
        let color = temperature_scale::color_for(self.live_temperature);
        painter.styled_line(x, plot.bottom() as f32, x, y, color.with_alpha(0xC0), 1.5, Stroke::Dash);
        painter.fill_circle(x, y, 9.0, color.with_alpha(0x40));
        painter.fill_circle(x, y, 4.5, color);
        // Just above the point it labels; below it where the curve runs along the top.
        let tag_top = if y - 34.0 >= plot.y as f32 - 10.0 {
            y - 34.0
        } else {
            y + 12.0
        };
        let text = l10n::format(
            "CurveEditor_Now",
            &[
                &format::temperature(Some(self.live_temperature), self.fahrenheit),
                &format::percent(Some(percent)),
            ],
        );
        draw_tag(painter, label, (x, tag_top), &text, plot, color, self.palette);
    }
}

/// A rounded tag with `text`, centred over `anchor` (its top) and kept inside the plot.
fn draw_tag(
    painter: &mut Painter,
    style: &TextStyle,
    anchor: (f32, f32),
    text: &str,
    plot: Plot,
    accent: Color,
    palette: &Palette,
) {
    // Tags hold words: shape and order them in the app's language.
    let right_to_left = l10n::is_right_to_left();
    let style = TextStyle {
        right_to_left,
        ..*style
    };
    let (text_width, text_height) = painter.measure(text, &style);
    let (left, width) = fit_label(anchor.0, text_width + 16.0, plot.x as f32, plot.width as f32);
    if width <= 0.0 {
        return;
    }
    let height = text_height + 8.0;
    let top = (plot.y as f32 - 10.0).max(anchor.1);
    painter.clipped(left, top, width, height, |painter| {
        painter.fill_rounded_rect(left, top, width, height, 6.0, palette.surface());
        painter.stroke_rounded_rect(left, top, width, height, 6.0, accent, 1.0);
        // Right-to-left text starts at its right edge.
        let x = if right_to_left { left + width - 8.0 } else { left + 8.0 };
        painter.text(text, x, top + 4.0, &style, palette.text_primary());
    });
}

#[cfg(test)]
mod tests {
    use super::fit_label;

    /// Labels fit narrow and zero-width plots without invalid clamp bounds (C#'s CurveLabelTests).
    #[test]
    fn labels_fit_narrow_and_zero_width_plots() {
        let cases = [
            ((80.0, 60.0, 10.0, 120.0), (50.0, 60.0)),
            ((80.0, 200.0, 10.0, 40.0), (10.0, 40.0)),
            ((80.0, 200.0, 10.0, 0.0), (10.0, 0.0)),
            ((-100.0, 50.0, 10.0, 120.0), (10.0, 50.0)),
            ((1000.0, 50.0, 10.0, 120.0), (80.0, 50.0)),
        ];
        for ((anchor, measured, plot_left, plot_width), expected) in cases {
            assert_eq!(
                fit_label(anchor, measured, plot_left, plot_width),
                expected,
                "anchor {anchor}, width {measured}"
            );
        }
    }
}
