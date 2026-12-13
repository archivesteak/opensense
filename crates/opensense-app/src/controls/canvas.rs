//! Controls drawn with Direct2D: a composition drawing surface shown by a sprite visual inside the control's element,
//! redrawn when its input, size, scale or theme changes. Drawing surfaces blend with what lies behind them (a swap
//! chain's transparent pixels showed the window's backdrop instead of the card). Pictures stay left to right in
//! right-to-left languages.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_F, D2D1_COLOR_F, D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_FILL_MODE_ALTERNATE,
    D2D1_GRADIENT_STOP,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, CLSID_D2D1Opacity, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_BUFFER_PRECISION_8BPC_UNORM_SRGB,
    D2D1_CAP_STYLE_FLAT, D2D1_CAP_STYLE_ROUND, D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED, D2D1_COLOR_SPACE_SRGB,
    D2D1_DASH_STYLE_DASH, D2D1_DASH_STYLE_SOLID, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_OPTIONS,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_LINE_JOIN_MITER, D2D1_LINE_JOIN_ROUND, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_OPACITY_PROP_OPACITY,
    D2D1_PROPERTY_TYPE_FLOAT, D2D1_QUADRATIC_BEZIER_SEGMENT, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES1,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE, D2D1CreateFactory, ID2D1Brush,
    ID2D1CommandList, ID2D1Device, ID2D1DeviceContext, ID2D1Effect, ID2D1Factory1, ID2D1Geometry, ID2D1GeometrySink,
    ID2D1PathGeometry, ID2D1SolidColorBrush, ID2D1StrokeStyle, ID2D1StrokeStyle1,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_READING_DIRECTION_LEFT_TO_RIGHT,
    DWRITE_READING_DIRECTION_RIGHT_TO_LEFT, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows_core::{HSTRING, IUnknown, Interface, Result};
use windows_numerics::{Matrix3x2, Matrix4x4, Vector2};
use windows_reactor::{
    Border, Component, ComponentContext, CompositionHostEvent, ElementObservation, ElementRef, Grid, PointerCallback,
    View, ViewContext,
};

use crate::winui::bindings::{
    CompositionDrawingSurface, CompositionGraphicsDevice, CompositionStretch, Compositor, DirectXAlphaMode,
    DirectXPixelFormat, Size, SizeInt32, SpriteVisual,
};

/// A colour with straight alpha (A, R, G, B bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Color {
    pub a: u8,
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const TRANSPARENT: Self = Self::argb(0, 0, 0, 0);
    pub const WHITE: Self = Self::argb(0xFF, 0xFF, 0xFF, 0xFF);

    pub const fn argb(a: u8, r: u8, g: u8, b: u8) -> Self {
        Self { a, r, g, b }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::argb(0xFF, r, g, b)
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    fn d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: f32::from(self.r) / 255.0,
            g: f32::from(self.g) / 255.0,
            b: f32::from(self.b) / 255.0,
            a: f32::from(self.a) / 255.0,
        }
    }
}

impl From<windows_reactor::Color> for Color {
    fn from(color: windows_reactor::Color) -> Self {
        Self::argb(color.a, color.r, color.g, color.b)
    }
}

impl From<Color> for windows_reactor::Color {
    fn from(color: Color) -> Self {
        Self::argb(color.a, color.r, color.g, color.b)
    }
}

/// The colours a drawing follows: the window's theme and Windows' accent colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub light: bool,
    /// Windows' accent in the shade WinUI's accent fill uses: AccentDark1 on light, AccentLight2 on dark.
    pub accent: Color,
}

impl Palette {
    pub fn text_primary(&self) -> Color {
        if self.light {
            Color::argb(0xE4, 0, 0, 0)
        } else {
            Color::WHITE
        }
    }

    pub fn text_secondary(&self) -> Color {
        if self.light {
            Color::argb(0x9E, 0, 0, 0)
        } else {
            Color::argb(0xC5, 0xFF, 0xFF, 0xFF)
        }
    }

    pub fn text_tertiary(&self) -> Color {
        if self.light {
            Color::argb(0x72, 0, 0, 0)
        } else {
            Color::argb(0x87, 0xFF, 0xFF, 0xFF)
        }
    }

    pub fn track(&self) -> Color {
        if self.light {
            Color::argb(0x18, 0, 0, 0)
        } else {
            Color::argb(0x1F, 0xFF, 0xFF, 0xFF)
        }
    }

    pub fn grid_line(&self) -> Color {
        if self.light {
            Color::argb(0x14, 0, 0, 0)
        } else {
            Color::argb(0x16, 0xFF, 0xFF, 0xFF)
        }
    }

    pub fn surface(&self) -> Color {
        if self.light {
            Color::rgb(0xFB, 0xFB, 0xFB)
        } else {
            Color::rgb(0x2B, 0x2B, 0x2B)
        }
    }
}

/// What a canvas control draws: its data, compared to skip redraws that change nothing.
pub trait Drawing: Clone + PartialEq + 'static {
    /// Draws at `width` × `height` DIPs onto a cleared (transparent) surface.
    fn draw(&self, painter: &mut Painter, width: f32, height: f32, palette: &Palette);
}

#[derive(Clone, PartialEq)]
pub struct CanvasInput<D: Drawing> {
    pub drawing: D,
    pub palette: Palette,
    /// Pointer input, in DIPs of the (never mirrored) picture.
    pub on_pointer_pressed: Option<PointerCallback>,
    pub on_pointer_moved: Option<PointerCallback>,
    pub on_pointer_released: Option<PointerCallback>,
    pub on_pointer_exited: Option<PointerCallback>,
}

impl<D: Drawing> CanvasInput<D> {
    pub fn new(drawing: D, palette: Palette) -> Self {
        Self {
            drawing,
            palette,
            on_pointer_pressed: None,
            on_pointer_moved: None,
            on_pointer_released: None,
            on_pointer_exited: None,
        }
    }
}

pub struct Canvas<D: Drawing> {
    host: ElementRef<Grid>,
    state: Rc<RefCell<CanvasState<D>>>,
    _host: ElementObservation,
}

struct CanvasState<D: Drawing> {
    drawing: D,
    palette: Palette,
    surface: HostedSurface,
}

impl<D: Drawing> Component for Canvas<D> {
    type Input = CanvasInput<D>;
    type Message = ();

    fn create(input: &Self::Input, _: &ComponentContext<Self>) -> Self {
        let host = ElementRef::<Grid>::new();
        let state = Rc::new(RefCell::new(CanvasState {
            drawing: input.drawing.clone(),
            palette: input.palette,
            surface: HostedSurface::default(),
        }));
        let weak = Rc::downgrade(&state);
        let reference = host.clone();
        let observation = host.observe_composition_host(move |event| {
            let Some(state) = weak.upgrade() else { return };
            let mut state = state.borrow_mut();
            if state.surface.on_event(event, &reference) {
                state.render();
            }
        });
        Self {
            host,
            state,
            _host: observation,
        }
    }

    fn input_changed(&mut self, input: &Self::Input, _: &ComponentContext<Self>) {
        let mut state = self.state.borrow_mut();
        if state.drawing != input.drawing || state.palette != input.palette {
            state.drawing = input.drawing.clone();
            state.palette = input.palette;
            state.render();
        }
    }

    fn view(&self, input: &Self::Input, _: &mut ViewContext<Self>) -> View {
        let mut border = Border::new().content(Grid::new().element_ref(&self.host));
        let pointer = input.on_pointer_pressed.is_some()
            || input.on_pointer_moved.is_some()
            || input.on_pointer_released.is_some()
            || input.on_pointer_exited.is_some();
        if pointer {
            // Hit-testable where nothing is drawn too.
            border = border.background(windows_reactor::Color::argb(0, 0, 0, 0));
        }
        if let Some(callback) = &input.on_pointer_pressed {
            border = border
                .on_pointer_pressed(callback.clone())
                .capture_pointer_on_press(true);
        }
        if let Some(callback) = &input.on_pointer_moved {
            border = border.on_pointer_moved(callback.clone());
        }
        if let Some(callback) = &input.on_pointer_released {
            border = border.on_pointer_released(callback.clone());
        }
        if let Some(callback) = &input.on_pointer_exited {
            border = border.on_pointer_exited(callback.clone());
        }
        border.into()
    }
}

impl<D: Drawing> CanvasState<D> {
    fn render(&mut self) {
        let (drawing, palette) = (&self.drawing, &self.palette);
        self.surface
            .draw(&mut |painter, width, height| drawing.draw(painter, width, height, palette));
    }
}

/// A drawing in a host element: its visual is made once the element is in the window, and it follows the element's
/// size and scale. For controls with state of their own (the lighting previews).
#[derive(Default)]
pub struct HostedSurface {
    visual: Option<SpriteVisual>,
    surface: SurfaceCanvas,
    /// The host's size (DIPs) and scale.
    pub size: (f64, f64),
    pub scale: f64,
}

impl HostedSurface {
    /// Takes the host's composition event; true when the drawing must be made again.
    pub fn on_event(&mut self, event: CompositionHostEvent, host: &ElementRef<Grid>) -> bool {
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
                            _ = host.request_set_child_visual(Some(unknown), |_| {});
                        }
                        self.visual = Some(visual);
                    }
                    Err(error) => log::warn!("Could not create a drawing's visual: {error}"),
                }
                self.size = (width, height);
                self.scale = scale;
                true
            }
            CompositionHostEvent::Metrics { width, height, scale } => {
                let changed = (width, height, scale) != (self.size.0, self.size.1, self.scale);
                self.size = (width, height);
                self.scale = scale;
                changed
            }
        }
    }

    pub fn is_ready(&self) -> bool {
        self.visual.is_some()
    }

    pub fn draw(&mut self, draw: &mut dyn FnMut(&mut Painter, f32, f32)) {
        if let Some(visual) = &self.visual {
            self.surface.draw(visual, self.size.0, self.size.1, self.scale, draw);
        }
    }
}

/// A Direct2D drawing on a composition drawing surface, shown by a sprite visual: a canvas's picture, or the fan
/// rotor's impeller.
#[derive(Default)]
pub struct SurfaceCanvas {
    target: Option<SurfaceTarget>,
}

struct SurfaceTarget {
    surface: CompositionDrawingSurface,
    graphics: Rc<Graphics>,
    pixels: (u32, u32),
}

impl SurfaceCanvas {
    /// Draws `width` × `height` DIPs at `scale` onto `visual`, which is sized to the drawing's whole pixels (a surface
    /// pixel is a screen pixel) and kept left to right in a right-to-left window.
    pub fn draw(
        &mut self,
        visual: &SpriteVisual,
        width: f64,
        height: f64,
        scale: f64,
        draw: &mut dyn FnMut(&mut Painter, f32, f32),
    ) {
        if width <= 0.0 || height <= 0.0 || scale <= 0.0 {
            return;
        }
        let pixels = (
            ((width * scale).ceil() as u32).max(1),
            ((height * scale).ceil() as u32).max(1),
        );
        // A lost device (driver update, GPU reset) is rebuilt once and drawn again.
        for _ in 0..2 {
            match self.try_draw(visual, pixels, scale as f32, (width as f32, height as f32), draw) {
                Ok(()) => break,
                Err(error) => {
                    log::warn!("A drawing failed: {error}");
                    self.target = None;
                    Graphics::reset();
                }
            }
        }
        let size = Vector2 {
            x: pixels.0 as f32 / scale as f32,
            y: pixels.1 as f32 / scale as f32,
        };
        _ = visual.SetSize(size);
        if crate::localization::is_right_to_left() {
            // The element's mirroring applies to its child visuals too: mirror back so drawings stay left to right.
            // Composition applies the matrix about the visual's own origin and before its centre point, rotation and
            // offset (seen on screen: a bare mirror moved every drawing one width over and set the fans' impellers
            // circling), so the matrix brings the drawing back itself: x → width − x.
            _ = visual.SetTransformMatrix(Matrix4x4 {
                m11: -1.0,
                m22: 1.0,
                m33: 1.0,
                m41: size.x,
                m44: 1.0,
                ..Default::default()
            });
        }
    }

    fn try_draw(
        &mut self,
        visual: &SpriteVisual,
        pixels: (u32, u32),
        scale: f32,
        (width, height): (f32, f32),
        draw: &mut dyn FnMut(&mut Painter, f32, f32),
    ) -> Result<()> {
        let graphics = Graphics::get()?;
        if self
            .target
            .as_ref()
            .is_some_and(|target| !Rc::ptr_eq(&target.graphics, &graphics))
        {
            self.target = None;
        }
        if self.target.is_none() {
            let compositor = visual.Compositor()?;
            let surface = graphics.composition_device(&compositor)?.CreateDrawingSurface(
                Size {
                    Width: pixels.0 as f32,
                    Height: pixels.1 as f32,
                },
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                DirectXAlphaMode::Premultiplied,
            )?;
            let brush = compositor.CreateSurfaceBrushWithSurface(&surface)?;
            brush.SetStretch(CompositionStretch::Fill)?;
            visual.SetBrush(&brush)?;
            self.target = Some(SurfaceTarget {
                surface,
                graphics: Rc::clone(&graphics),
                pixels,
            });
        }
        let target = self.target.as_mut().unwrap();
        if target.pixels != pixels {
            target.surface.Resize(SizeInt32 {
                Width: pixels.0 as i32,
                Height: pixels.1 as i32,
            })?;
            target.pixels = pixels;
        }
        let interop: ICompositionDrawingSurfaceInterop = target.surface.cast()?;
        let mut offset = POINT::default();
        let mut raw = std::ptr::null_mut();
        let context = unsafe {
            interop
                .BeginDraw(std::ptr::null(), &ID2D1DeviceContext::IID, &mut raw, &mut offset)
                .ok()?;
            ID2D1DeviceContext::from_raw(raw)
        };
        // The surface may sit anywhere in a shared texture: draw at its offset, within its bounds.
        let bounds = rect(0.0, 0.0, pixels.0 as f32 / scale, pixels.1 as f32 / scale);
        unsafe {
            context.SetDpi(96.0 * scale, 96.0 * scale);
            context.SetTransform(&Matrix3x2::translation(
                offset.x as f32 / scale,
                offset.y as f32 / scale,
            ));
            context.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            context.PushAxisAlignedClip(&bounds, D2D1_ANTIALIAS_MODE_ALIASED);
            context.Clear(Some(&Color::TRANSPARENT.d2d()));
            let mut painter = Painter::new(&context, &graphics);
            draw(&mut painter, width, height);
            let draw_error = painter.error.take();
            drop(painter);
            context.PopAxisAlignedClip();
            let end_result = interop.EndDraw().ok();
            if let Some(error) = draw_error {
                return Err(error);
            }
            end_result
        }
    }
}

use interop::{ICompositionDrawingSurfaceInterop, ICompositorInterop};

// The interfaces keep the header's method names, as the windows crate's own bindings do; the lint can't be allowed
// on the traits themselves (the interface macro takes no other attributes).
#[allow(non_snake_case)]
mod interop {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows_core::{GUID, HRESULT, IUnknown};

    /// Microsoft.UI.Composition.Interop.h's `ICompositorInterop`: a composition graphics device over a Direct2D
    /// device.
    #[windows_core::interface("FAB19398-6D19-4D8A-B752-8F096C396069")]
    pub unsafe trait ICompositorInterop: IUnknown {
        pub fn CreateGraphicsDevice(
            &self,
            rendering_device: *mut core::ffi::c_void,
            result: *mut *mut core::ffi::c_void,
        ) -> HRESULT;
    }

    /// Microsoft.UI.Composition.Interop.h's `ICompositionDrawingSurfaceInterop`: Direct2D drawing on a drawing surface.
    #[windows_core::interface("2D6355C2-AD57-4EAE-92E4-4C3EFF65D578")]
    pub unsafe trait ICompositionDrawingSurfaceInterop: IUnknown {
        pub fn BeginDraw(
            &self,
            update_rect: *const RECT,
            iid: *const GUID,
            update_object: *mut *mut core::ffi::c_void,
            update_offset: *mut POINT,
        ) -> HRESULT;
        pub fn EndDraw(&self) -> HRESULT;
    }
}

type TextFormatKey = (String, u32, i32, i32, bool, bool);
const MAX_CACHED_TEXT_FORMATS: usize = 128;

/// One Direct3D/Direct2D device for every canvas on the UI thread.
pub struct Graphics {
    generation: u64,
    d2d_factory: ID2D1Factory1,
    d2d_device: ID2D1Device,
    dwrite: IDWriteFactory,
    stroke_round_join: ID2D1StrokeStyle,
    stroke_round_caps: ID2D1StrokeStyle,
    stroke_dash: ID2D1StrokeStyle,
    text_formats: RefCell<HashMap<TextFormatKey, IDWriteTextFormat>>,
    /// Reusable offscreen device context for recording command lists and hosting device-scoped effects.
    scratch_context: RefCell<Option<ID2D1DeviceContext>>,
    /// Reusable GaussianBlur -> Opacity effect pair (inputs cleared after each draw).
    glow_effects: RefCell<Option<(ID2D1Effect, ID2D1Effect)>>,
    /// The composition graphics device over `d2d_device`, for the compositor it was made with.
    composition: RefCell<Option<(Compositor, CompositionGraphicsDevice)>>,
}

thread_local! {
    static GRAPHICS: RefCell<Option<Rc<Graphics>>> = const { RefCell::new(None) };
    static GRAPHICS_GENERATION: Cell<u64> = const { Cell::new(0) };
}

impl Graphics {
    fn get() -> Result<Rc<Self>> {
        GRAPHICS.with(|graphics| {
            if let Some(graphics) = graphics.borrow().as_ref() {
                return Ok(Rc::clone(graphics));
            }
            let generation = GRAPHICS_GENERATION.with(|g| {
                let next = g.get().wrapping_add(1).max(1);
                g.set(next);
                next
            });
            let created = Rc::new(Self::create(generation)?);
            *graphics.borrow_mut() = Some(Rc::clone(&created));
            Ok(created)
        })
    }

    fn reset() {
        GRAPHICS.with(|graphics| graphics.borrow_mut().take());
    }

    fn create(generation: u64) -> Result<Self> {
        let d3d = create_d3d(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create_d3d(D3D_DRIVER_TYPE_WARP))?;
        unsafe {
            let dxgi_device: IDXGIDevice = d3d.cast()?;
            let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(
                D2D1_FACTORY_TYPE_SINGLE_THREADED,
                Some(&D2D1_FACTORY_OPTIONS::default()),
            )?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let stroke_round_join = create_stroke_style(&d2d_factory, Stroke::RoundJoin)?;
            let stroke_round_caps = create_stroke_style(&d2d_factory, Stroke::RoundCaps)?;
            let stroke_dash = create_stroke_style(&d2d_factory, Stroke::Dash)?;
            Ok(Self {
                generation,
                d2d_factory,
                d2d_device,
                dwrite,
                stroke_round_join,
                stroke_round_caps,
                stroke_dash,
                text_formats: RefCell::new(HashMap::new()),
                scratch_context: RefCell::new(None),
                glow_effects: RefCell::new(None),
                composition: RefCell::new(None),
            })
        }
    }

    fn take_scratch_context(&self) -> Result<ID2D1DeviceContext> {
        if let Some(context) = self.scratch_context.borrow_mut().take() {
            return Ok(context);
        }
        unsafe { self.d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }
    }

    fn put_scratch_context(&self, context: ID2D1DeviceContext) {
        let mut slot = self.scratch_context.borrow_mut();
        if slot.is_none() {
            *slot = Some(context);
        }
    }

    fn take_glow_effects(&self) -> Result<(ID2D1Effect, ID2D1Effect)> {
        if let Some(effects) = self.glow_effects.borrow_mut().take() {
            return Ok(effects);
        }
        let context = self.take_scratch_context()?;
        let created = unsafe {
            context
                .CreateEffect(&CLSID_D2D1GaussianBlur)
                .and_then(|b| context.CreateEffect(&CLSID_D2D1Opacity).map(|f| (b, f)))
        };
        self.put_scratch_context(context);
        created
    }

    fn put_glow_effects(&self, effects: (ID2D1Effect, ID2D1Effect)) {
        let mut slot = self.glow_effects.borrow_mut();
        if slot.is_none() {
            *slot = Some(effects);
        }
    }

    fn text_format(&self, style: &TextStyle, centred: bool) -> Result<IDWriteTextFormat> {
        let key: TextFormatKey = (
            style.family.to_owned(),
            style.size.to_bits(),
            style.weight.0,
            style.alignment.0,
            centred,
            style.right_to_left,
        );
        if let Some(format) = self.text_formats.borrow().get(&key) {
            return Ok(format.clone());
        }
        let format = unsafe {
            let format = self.dwrite.CreateTextFormat(
                &HSTRING::from(style.family),
                None,
                style.weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                style.size,
                &HSTRING::from(crate::localization::current()),
            )?;
            _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            _ = format.SetTextAlignment(style.alignment);
            _ = format.SetParagraphAlignment(if centred {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            });
            _ = format.SetReadingDirection(if style.right_to_left {
                DWRITE_READING_DIRECTION_RIGHT_TO_LEFT
            } else {
                DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
            });
            format
        };
        let mut cache = self.text_formats.borrow_mut();
        if cache.len() >= MAX_CACHED_TEXT_FORMATS {
            cache.clear();
        }
        cache.insert(key, format.clone());
        Ok(format)
    }

    fn composition_device(&self, compositor: &Compositor) -> Result<CompositionGraphicsDevice> {
        let mut cached = self.composition.borrow_mut();
        if let Some((owner, device)) = cached.as_ref()
            && owner == compositor
        {
            return Ok(device.clone());
        }
        let interop: ICompositorInterop = compositor.cast()?;
        let mut raw = std::ptr::null_mut();
        let device = unsafe {
            interop.CreateGraphicsDevice(self.d2d_device.as_raw(), &mut raw).ok()?;
            CompositionGraphicsDevice::from_raw(raw)
        };
        *cached = Some((compositor.clone(), device.clone()));
        Ok(device)
    }
}

fn create_stroke_style(factory: &ID2D1Factory1, stroke: Stroke) -> Result<ID2D1StrokeStyle> {
    let (cap, join) = match stroke {
        Stroke::Plain | Stroke::Dash => (D2D1_CAP_STYLE_FLAT, D2D1_LINE_JOIN_MITER),
        Stroke::RoundJoin => (D2D1_CAP_STYLE_FLAT, D2D1_LINE_JOIN_ROUND),
        Stroke::RoundCaps => (D2D1_CAP_STYLE_ROUND, D2D1_LINE_JOIN_MITER),
    };
    let properties = D2D1_STROKE_STYLE_PROPERTIES1 {
        startCap: cap,
        endCap: cap,
        dashCap: cap,
        lineJoin: join,
        miterLimit: 10.0,
        dashStyle: if stroke == Stroke::Dash {
            D2D1_DASH_STYLE_DASH
        } else {
            D2D1_DASH_STYLE_SOLID
        },
        ..Default::default()
    };
    let style: ID2D1StrokeStyle1 = unsafe { factory.CreateStrokeStyle(&properties, None)? };
    Ok(style.into())
}

fn create_d3d(driver: D3D_DRIVER_TYPE) -> Result<ID3D11Device> {
    let mut device = None;
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
    }
    device.ok_or_else(|| windows_core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))
}

/// Text as a canvas draws it: Segoe UI with no wrapping by default, plus what the controls set.
#[derive(Clone, Copy)]
pub struct TextStyle<'a> {
    pub family: &'a str,
    pub size: f32,
    pub weight: DWRITE_FONT_WEIGHT,
    pub alignment: DWRITE_TEXT_ALIGNMENT,
    pub right_to_left: bool,
}

impl Default for TextStyle<'_> {
    fn default() -> Self {
        Self {
            family: "Segoe UI",
            size: 14.0,
            weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT_NORMAL,
            alignment: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_LEADING,
            right_to_left: false,
        }
    }
}

pub struct Painter<'a> {
    context: &'a ID2D1DeviceContext,
    graphics: &'a Graphics,
    solid_brush: Option<ID2D1SolidColorBrush>,
    error: Option<windows_core::Error>,
}

impl<'a> Painter<'a> {
    fn new(context: &'a ID2D1DeviceContext, graphics: &'a Graphics) -> Self {
        Self {
            context,
            graphics,
            solid_brush: None,
            error: None,
        }
    }

    /// Monotonic generation of the current Direct2D device/factory; changes after device loss.
    pub fn graphics_generation(&self) -> u64 {
        self.graphics.generation
    }

    /// True once any Direct2D/DirectWrite resource call failed during this draw pass.
    pub fn has_error(&self) -> bool {
        self.error.is_some()
    }

    fn record_error(&mut self, error: windows_core::Error) {
        if self.error.is_none() {
            self.error = Some(error);
        }
    }

    fn check<T>(&mut self, result: Result<T>) -> Option<T> {
        if self.error.is_some() {
            return None;
        }
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                self.error = Some(error);
                None
            }
        }
    }

    fn brush(&mut self, color: Color) -> Option<&ID2D1SolidColorBrush> {
        if self.error.is_some() {
            return None;
        }
        let color = color.d2d();
        if let Some(brush) = self.solid_brush.as_ref() {
            unsafe { brush.SetColor(&color) };
            return self.solid_brush.as_ref();
        }
        let created = unsafe { self.context.CreateSolidColorBrush(&color, None) };
        let brush = self.check(created)?;
        Some(self.solid_brush.insert(brush))
    }

    pub fn fill_rounded_rect(&mut self, x: f32, y: f32, width: f32, height: f32, radius: f32, color: Color) {
        let context = self.context;
        let Some(brush) = self.brush(color) else { return };
        let rounded = D2D1_ROUNDED_RECT {
            rect: rect(x, y, width, height),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { context.FillRoundedRectangle(&rounded, brush) };
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Win2D's DrawRoundedRectangle: rectangle, radius, colour and width"
    )]
    pub fn stroke_rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Color, stroke: f32) {
        let context = self.context;
        let Some(brush) = self.brush(color) else { return };
        let rounded = D2D1_ROUNDED_RECT {
            rect: rect(x, y, w, h),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { context.DrawRoundedRectangle(&rounded, brush, stroke, None) };
    }

    pub fn fill_circle(&mut self, x: f32, y: f32, radius: f32, color: Color) {
        let context = self.context;
        let Some(brush) = self.brush(color) else { return };
        let ellipse = D2D1_ELLIPSE {
            point: point(x, y),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { context.FillEllipse(&ellipse, brush) };
    }

    pub fn stroke_circle(&mut self, x: f32, y: f32, radius: f32, color: Color, stroke: f32) {
        let context = self.context;
        let Some(brush) = self.brush(color) else { return };
        let ellipse = D2D1_ELLIPSE {
            point: point(x, y),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { context.DrawEllipse(&ellipse, brush, stroke, None) };
    }

    pub fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Color, stroke: f32) {
        let context = self.context;
        let Some(brush) = self.brush(color) else { return };
        unsafe { context.DrawLine(point(x1, y1), point(x2, y2), brush, stroke, None) };
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Win2D's DrawLine: two points, colour, width and style"
    )]
    pub fn styled_line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Color, width: f32, stroke: Stroke) {
        let context = self.context;
        let style = self.stroke_style(stroke);
        let Some(brush) = self.brush(color) else { return };
        unsafe { context.DrawLine(point(x1, y1), point(x2, y2), brush, width, style) };
    }

    fn stroke_style(&self, stroke: Stroke) -> Option<&'a ID2D1StrokeStyle> {
        match stroke {
            Stroke::Plain => None,
            Stroke::RoundJoin => Some(&self.graphics.stroke_round_join),
            Stroke::RoundCaps => Some(&self.graphics.stroke_round_caps),
            Stroke::Dash => Some(&self.graphics.stroke_dash),
        }
    }

    /// A brush that blends `stops` (position 0–1, colour) along the line from `start` to `end` (clamped,
    /// premultiplied interpolation).
    pub fn linear_gradient(&mut self, stops: &[(f32, Color)], start: (f32, f32), end: (f32, f32)) -> Brush {
        if self.error.is_some() {
            return Brush(None);
        }
        let stops: Vec<D2D1_GRADIENT_STOP> = stops
            .iter()
            .map(|&(position, color)| D2D1_GRADIENT_STOP {
                position,
                color: color.d2d(),
            })
            .collect();
        let created = unsafe {
            let collection = self.context.CreateGradientStopCollection(
                &stops,
                D2D1_COLOR_SPACE_SRGB,
                D2D1_COLOR_SPACE_SRGB,
                D2D1_BUFFER_PRECISION_8BPC_UNORM_SRGB,
                D2D1_EXTEND_MODE_CLAMP,
                D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED,
            );
            collection.and_then(|collection| {
                let properties = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: point(start.0, start.1),
                    endPoint: point(end.0, end.1),
                };
                self.context
                    .CreateLinearGradientBrush(&properties, None, &collection)
                    .map(Into::into)
            })
        };
        Brush(self.check(created))
    }

    pub fn fill_path_with(&mut self, path: &Path, brush: &Brush) {
        if self.error.is_some() {
            return;
        }
        if let (Some(geometry), Some(brush)) = (&path.0, &brush.0) {
            unsafe { self.context.FillGeometry(geometry, brush, None) };
        }
    }

    pub fn stroke_path_with(&mut self, path: &Path, brush: &Brush, width: f32, stroke: Stroke) {
        if self.error.is_some() {
            return;
        }
        if let (Some(geometry), Some(brush)) = (&path.0, &brush.0) {
            let style = self.stroke_style(stroke);
            unsafe { self.context.DrawGeometry(geometry, brush, width, style) };
        }
    }

    pub fn path(&mut self) -> PathBuilder {
        if self.error.is_some() {
            return PathBuilder::empty();
        }
        let created = unsafe {
            self.graphics
                .d2d_factory
                .CreatePathGeometry()
                .and_then(|geometry| geometry.Open().map(|sink| (geometry, sink)))
        };
        match self.check(created) {
            Some((geometry, sink)) => PathBuilder {
                geometry: Some(geometry.into()),
                sink: Some(sink),
                open: false,
            },
            None => PathBuilder::empty(),
        }
    }

    pub fn fill_path(&mut self, path: &Path, color: Color) {
        let Some(geometry) = &path.0 else { return };
        let context = self.context;
        let Some(brush) = self.brush(color) else { return };
        unsafe { context.FillGeometry(geometry, brush, None) };
    }

    pub fn stroke_path(&mut self, path: &Path, color: Color, width: f32, stroke: Stroke) {
        let Some(geometry) = &path.0 else { return };
        let context = self.context;
        let style = self.stroke_style(stroke);
        let Some(brush) = self.brush(color) else { return };
        unsafe { context.DrawGeometry(geometry, brush, width, style) };
    }

    fn layout(&mut self, text: &str, style: &TextStyle) -> Option<IDWriteTextLayout> {
        self.layout_in(text, style, 0.0, 0.0, false)
    }

    /// A layout `width` × `height` (0 × 0: as wide and high as the text), its lines `centred` vertically or at the top.
    fn layout_in(
        &mut self,
        text: &str,
        style: &TextStyle,
        width: f32,
        height: f32,
        centred: bool,
    ) -> Option<IDWriteTextLayout> {
        if self.error.is_some() {
            return None;
        }
        let format = self.check(self.graphics.text_format(style, centred))?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        let layout = unsafe { self.graphics.dwrite.CreateTextLayout(&wide, &format, width, height) };
        self.check(layout)
    }

    /// The text's width and height.
    pub fn measure(&mut self, text: &str, style: &TextStyle) -> (f32, f32) {
        let Some(layout) = self.layout(text, style) else {
            return (0.0, 0.0);
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { _ = layout.GetMetrics(&mut metrics) };
        (metrics.widthIncludingTrailingWhitespace, metrics.height)
    }

    /// Draws `text` with its top-left (or, for trailing/centred alignment, its anchor) at `x`, `y`.
    pub fn text(&mut self, text: &str, x: f32, y: f32, style: &TextStyle, color: Color) {
        let Some(layout) = self.layout(text, style) else { return };
        let context = self.context;
        let Some(brush) = self.brush(color) else { return };
        unsafe {
            context.DrawTextLayout(point(x, y), &layout, brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        }
    }

    /// Draws `text` centred in a rectangle and clipped to it.
    #[allow(clippy::too_many_arguments)]
    pub fn text_in(&mut self, text: &str, x: f32, y: f32, width: f32, height: f32, style: &TextStyle, color: Color) {
        let style = TextStyle {
            alignment: DWRITE_TEXT_ALIGNMENT_CENTER,
            ..*style
        };
        let Some(layout) = self.layout_in(text, &style, width, height, true) else {
            return;
        };
        let context = self.context;
        let Some(brush) = self.brush(color) else { return };
        let options = D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP;
        unsafe { context.DrawTextLayout(point(x, y), &layout, brush, options) };
    }

    /// Clips drawing to a rectangle until the closure returns.
    pub fn clipped(&mut self, x: f32, y: f32, width: f32, height: f32, draw: impl FnOnce(&mut Self)) {
        if self.error.is_some() {
            return;
        }
        unsafe {
            self.context
                .PushAxisAlignedClip(&rect(x, y, width, height), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE)
        };
        draw(self);
        unsafe { self.context.PopAxisAlignedClip() };
    }

    /// Rounded rectangles (x, y, width, height) as one shape (alternate fill leaves empty where two overlap).
    pub fn rounded_rects(&mut self, rects: &[(f32, f32, f32, f32)], radius: f32) -> Path {
        if self.error.is_some() {
            return Path(None);
        }
        let factory = &self.graphics.d2d_factory;
        let mut geometries: Vec<Option<ID2D1Geometry>> = Vec::with_capacity(rects.len());
        for &(x, y, w, h) in rects {
            let rounded = D2D1_ROUNDED_RECT {
                rect: rect(x, y, w, h),
                radiusX: radius,
                radiusY: radius,
            };
            match unsafe { factory.CreateRoundedRectangleGeometry(&rounded) } {
                Ok(geometry) => geometries.push(Some(geometry.into())),
                Err(error) => {
                    self.record_error(error);
                    return Path(None);
                }
            }
        }
        let group = unsafe { factory.CreateGeometryGroup(D2D1_FILL_MODE_ALTERNATE, &geometries) };
        Path(self.check(group).map(Into::into))
    }

    /// Records what `draw` paints, to draw it later, once or more.
    pub fn record(&mut self, draw: impl FnOnce(&mut Painter)) -> Picture {
        if self.error.is_some() {
            return Picture(None);
        }
        let Some(context) = self.check(self.graphics.take_scratch_context()) else {
            return Picture(None);
        };
        let list = match unsafe { context.CreateCommandList() } {
            Ok(list) => list,
            Err(error) => {
                self.graphics.put_scratch_context(context);
                self.record_error(error);
                return Picture(None);
            }
        };
        let (mut dpi_x, mut dpi_y) = (96.0, 96.0);
        unsafe {
            self.context.GetDpi(&mut dpi_x, &mut dpi_y);
            context.SetDpi(dpi_x, dpi_y);
            context.SetTarget(&list);
            context.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            context.BeginDraw();
        }
        let mut child = Painter::new(&context, self.graphics);
        draw(&mut child);
        let child_error = child.error.take();
        drop(child);
        let end_result = unsafe { context.EndDraw(None, None) };
        unsafe { context.SetTarget(None) };
        self.graphics.put_scratch_context(context);
        let close_result = unsafe { list.Close() };
        if let Some(error) = child_error {
            self.record_error(error);
            return Picture(None);
        }
        if let Err(error) = end_result {
            self.record_error(error);
            return Picture(None);
        }
        if let Err(error) = close_result {
            self.record_error(error);
            return Picture(None);
        }
        Picture(Some(list))
    }

    pub fn draw_picture(&mut self, picture: &Picture) {
        if self.error.is_some() {
            return;
        }
        let Some(command_list) = &picture.0 else { return };
        let mode = D2D1_COMPOSITE_MODE_SOURCE_OVER;
        unsafe {
            self.context
                .DrawImage(command_list, None, None, D2D1_INTERPOLATION_MODE_LINEAR, mode)
        };
    }

    /// The picture blurred by `blur` (a standard deviation, in DIPs) and faded to `opacity`: the glow a light casts
    /// around it (Gaussian blur with a soft border under an opacity effect).
    pub fn draw_glow(&mut self, picture: &Picture, blur: f32, opacity: f32) {
        if self.error.is_some() {
            return;
        }
        let Some(command_list) = &picture.0 else { return };
        let Some((blurred, faded)) = self.check(self.graphics.take_glow_effects()) else {
            return;
        };
        let draw = || -> Result<()> {
            unsafe {
                blurred.SetInput(0, command_list, true);
                let deviation = D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32;
                blurred.SetValue(deviation, D2D1_PROPERTY_TYPE_FLOAT, &blur.to_le_bytes())?;
                faded.SetInput(0, &blurred.GetOutput()?, true);
                faded.SetValue(
                    D2D1_OPACITY_PROP_OPACITY.0 as u32,
                    D2D1_PROPERTY_TYPE_FLOAT,
                    &opacity.to_le_bytes(),
                )?;
                let mode = D2D1_COMPOSITE_MODE_SOURCE_OVER;
                self.context
                    .DrawImage(&faded.GetOutput()?, None, None, D2D1_INTERPOLATION_MODE_LINEAR, mode);
            }
            Ok(())
        };
        let result = draw();
        // Always release inputs so the command list is not kept alive by cached effects.
        unsafe {
            faded.SetInput(0, None, true);
            blurred.SetInput(0, None, true);
        }
        if let Err(error) = result {
            log::warn!("A glow could not be drawn: {error}");
            self.record_error(error);
        } else {
            self.graphics.put_glow_effects((blurred, faded));
        }
    }
}

/// A recorded drawing ([`Painter::record`]).
pub struct Picture(Option<ID2D1CommandList>);

/// How a stroke's ends and corners look: plain (flat ends, mitred corners), rounded, or dashed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stroke {
    Plain,
    RoundJoin,
    RoundCaps,
    Dash,
}

pub struct Brush(Option<ID2D1Brush>);

pub struct Path(Option<ID2D1Geometry>);

pub struct PathBuilder {
    geometry: Option<ID2D1PathGeometry>,
    sink: Option<ID2D1GeometrySink>,
    open: bool,
}

impl PathBuilder {
    fn empty() -> Self {
        Self {
            geometry: None,
            sink: None,
            open: false,
        }
    }

    pub fn begin(self, x: f32, y: f32, filled: bool) -> Self {
        let Some(sink) = &self.sink else { return self };
        let begin = if filled {
            D2D1_FIGURE_BEGIN_FILLED
        } else {
            D2D1_FIGURE_BEGIN_HOLLOW
        };
        unsafe { sink.BeginFigure(point(x, y), begin) };
        Self { open: true, ..self }
    }

    pub fn line_to(self, x: f32, y: f32) -> Self {
        if let Some(sink) = &self.sink {
            unsafe { sink.AddLine(point(x, y)) };
        }
        self
    }

    pub fn quad_to(self, control: (f32, f32), end: (f32, f32)) -> Self {
        if let Some(sink) = &self.sink {
            let bezier = D2D1_QUADRATIC_BEZIER_SEGMENT {
                point1: point(control.0, control.1),
                point2: point(end.0, end.1),
            };
            unsafe { sink.AddQuadraticBezier(&bezier) };
        }
        self
    }

    /// An arc of a circle to `x`, `y`.
    pub fn arc_to(self, x: f32, y: f32, radius: f32, clockwise: bool, large: bool) -> Self {
        if let Some(sink) = &self.sink {
            let arc = D2D1_ARC_SEGMENT {
                point: point(x, y),
                size: D2D_SIZE_F {
                    width: radius,
                    height: radius,
                },
                rotationAngle: 0.0,
                sweepDirection: if clockwise {
                    D2D1_SWEEP_DIRECTION_CLOCKWISE
                } else {
                    D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                },
                arcSize: if large {
                    D2D1_ARC_SIZE_LARGE
                } else {
                    D2D1_ARC_SIZE_SMALL
                },
            };
            unsafe { sink.AddArc(&arc) };
        }
        self
    }

    pub fn end(self, closed: bool) -> Self {
        if let Some(sink) = &self.sink {
            unsafe {
                sink.EndFigure(if closed {
                    D2D1_FIGURE_END_CLOSED
                } else {
                    D2D1_FIGURE_END_OPEN
                })
            };
        }
        Self { open: false, ..self }
    }

    pub fn build(self) -> Path {
        let builder = if self.open { self.end(false) } else { self };
        if let Some(sink) = &builder.sink
            && unsafe { sink.Close() }.is_err()
        {
            return Path(None);
        }
        Path(builder.geometry.map(Into::into))
    }
}

fn point(x: f32, y: f32) -> Vector2 {
    Vector2 { x, y }
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    }
}
