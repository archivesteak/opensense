//! Controls drawn with Direct2D (the C# app drew them with Win2D): a composition drawing surface shown by a sprite
//! visual inside the control's element, redrawn when its input, size, scale or theme changes. Drawing surfaces blend
//! with what lies behind them (a swap chain's transparent pixels showed the window's backdrop instead of the card).
//! Pictures stay left to right in right-to-left languages, as the C# app's canvases did.

use std::cell::RefCell;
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
    ID2D1PathGeometry, ID2D1StrokeStyle, ID2D1StrokeStyle1,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_READING_DIRECTION_LEFT_TO_RIGHT,
    DWRITE_READING_DIRECTION_RIGHT_TO_LEFT, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextLayout,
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

/// A colour with straight alpha, as Win2D's `Color` (A, R, G, B bytes).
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

/// The colours a drawing follows: the window's theme and Windows' accent colour (CanvasElement's helpers).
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
    /// The host's size (DIPs) and scale.
    size: (f64, f64),
    scale: f64,
    visual: Option<SpriteVisual>,
    surface: SurfaceCanvas,
}

impl<D: Drawing> Component for Canvas<D> {
    type Input = CanvasInput<D>;
    type Message = ();

    fn create(input: &Self::Input, _: &ComponentContext<Self>) -> Self {
        let host = ElementRef::<Grid>::new();
        let state = Rc::new(RefCell::new(CanvasState {
            drawing: input.drawing.clone(),
            palette: input.palette,
            size: (0.0, 0.0),
            scale: 1.0,
            visual: None,
            surface: SurfaceCanvas::default(),
        }));
        let weak = Rc::downgrade(&state);
        let reference = host.clone();
        let observation = host.observe_composition_host(move |event| {
            let Some(state) = weak.upgrade() else { return };
            let mut state = state.borrow_mut();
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
                            state.visual = Some(visual);
                        }
                        Err(error) => log::warn!("Could not create a drawing's visual: {error}"),
                    }
                    state.size = (width, height);
                    state.scale = scale;
                    state.render();
                }
                CompositionHostEvent::Metrics { width, height, scale } => {
                    if (width, height, scale) != (state.size.0, state.size.1, state.scale) {
                        state.size = (width, height);
                        state.scale = scale;
                        state.render();
                    }
                }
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
        let Some(visual) = &self.visual else { return };
        let (drawing, palette) = (&self.drawing, &self.palette);
        let draw = |painter: &mut Painter, width: f32, height: f32| drawing.draw(painter, width, height, palette);
        self.surface.draw(visual, self.size.0, self.size.1, self.scale, &draw);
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

    pub fn draw(&mut self, draw: &dyn Fn(&mut Painter, f32, f32)) {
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
        draw: &dyn Fn(&mut Painter, f32, f32),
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
            // The element's mirroring applies to its child visuals too: mirror back (C#'s CanvasElement stayed left to
            // right). Composition applies the matrix about the visual's own origin and before its centre point,
            // rotation and offset (seen on screen: a bare mirror moved every drawing one width over and set the fans'
            // impellers circling), so the matrix brings the drawing back itself: x → width − x.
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
        draw: &dyn Fn(&mut Painter, f32, f32),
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
            let mut painter = Painter {
                context: &context,
                graphics: &graphics,
            };
            draw(&mut painter, width, height);
            context.PopAxisAlignedClip();
            interop.EndDraw().ok()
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

/// One Direct3D/Direct2D device for every canvas on the UI thread.
pub struct Graphics {
    d2d_factory: ID2D1Factory1,
    d2d_device: ID2D1Device,
    dwrite: IDWriteFactory,
    /// The composition graphics device over `d2d_device`, for the compositor it was made with.
    composition: RefCell<Option<(Compositor, CompositionGraphicsDevice)>>,
}

thread_local! {
    static GRAPHICS: RefCell<Option<Rc<Graphics>>> = const { RefCell::new(None) };
}

impl Graphics {
    fn get() -> Result<Rc<Self>> {
        GRAPHICS.with(|graphics| {
            if let Some(graphics) = graphics.borrow().as_ref() {
                return Ok(Rc::clone(graphics));
            }
            let created = Rc::new(Self::create()?);
            *graphics.borrow_mut() = Some(Rc::clone(&created));
            Ok(created)
        })
    }

    fn reset() {
        GRAPHICS.with(|graphics| graphics.borrow_mut().take());
    }

    fn create() -> Result<Self> {
        let d3d = create_d3d(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create_d3d(D3D_DRIVER_TYPE_WARP))?;
        unsafe {
            let dxgi_device: IDXGIDevice = d3d.cast()?;
            let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(
                D2D1_FACTORY_TYPE_SINGLE_THREADED,
                Some(&D2D1_FACTORY_OPTIONS::default()),
            )?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            Ok(Self {
                d2d_factory,
                d2d_device,
                dwrite,
                composition: RefCell::new(None),
            })
        }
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

/// Text as a canvas draws it: Win2D's CanvasTextFormat defaults (Segoe UI, no wrapping) plus what the controls set.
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
}

impl Painter<'_> {
    fn brush(&self, color: Color) -> windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush {
        unsafe {
            self.context
                .CreateSolidColorBrush(&color.d2d(), None)
                .expect("a solid brush")
        }
    }

    pub fn fill_rounded_rect(&mut self, x: f32, y: f32, width: f32, height: f32, radius: f32, color: Color) {
        let rounded = D2D1_ROUNDED_RECT {
            rect: rect(x, y, width, height),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { self.context.FillRoundedRectangle(&rounded, &self.brush(color)) };
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Win2D's DrawRoundedRectangle: rectangle, radius, colour and width"
    )]
    pub fn stroke_rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Color, stroke: f32) {
        let rounded = D2D1_ROUNDED_RECT {
            rect: rect(x, y, w, h),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.context
                .DrawRoundedRectangle(&rounded, &self.brush(color), stroke, None)
        };
    }

    pub fn fill_circle(&mut self, x: f32, y: f32, radius: f32, color: Color) {
        let ellipse = D2D1_ELLIPSE {
            point: point(x, y),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { self.context.FillEllipse(&ellipse, &self.brush(color)) };
    }

    pub fn stroke_circle(&mut self, x: f32, y: f32, radius: f32, color: Color, stroke: f32) {
        let ellipse = D2D1_ELLIPSE {
            point: point(x, y),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe { self.context.DrawEllipse(&ellipse, &self.brush(color), stroke, None) };
    }

    pub fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Color, stroke: f32) {
        unsafe {
            self.context
                .DrawLine(point(x1, y1), point(x2, y2), &self.brush(color), stroke, None)
        };
    }

    /// A line in `stroke`'s style (Win2D's DrawLine with a CanvasStrokeStyle).
    #[expect(
        clippy::too_many_arguments,
        reason = "Win2D's DrawLine: two points, colour, width and style"
    )]
    pub fn styled_line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Color, width: f32, stroke: Stroke) {
        let style = self.stroke_style(stroke);
        unsafe {
            self.context
                .DrawLine(point(x1, y1), point(x2, y2), &self.brush(color), width, style.as_ref())
        };
    }

    fn stroke_style(&self, stroke: Stroke) -> Option<ID2D1StrokeStyle> {
        let (cap, join) = match stroke {
            Stroke::Plain => return None,
            Stroke::RoundJoin => (D2D1_CAP_STYLE_FLAT, D2D1_LINE_JOIN_ROUND),
            Stroke::RoundCaps => (D2D1_CAP_STYLE_ROUND, D2D1_LINE_JOIN_MITER),
            Stroke::Dash => (D2D1_CAP_STYLE_FLAT, D2D1_LINE_JOIN_MITER),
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
        let style: ID2D1StrokeStyle1 = unsafe {
            self.graphics
                .d2d_factory
                .CreateStrokeStyle(&properties, None)
                .expect("a stroke style")
        };
        Some(style.into())
    }

    /// A brush that blends `stops` (position 0–1, colour) along the line from `start` to `end` (Win2D's
    /// CanvasLinearGradientBrush: clamped, interpolated premultiplied).
    pub fn linear_gradient(&self, stops: &[(f32, Color)], start: (f32, f32), end: (f32, f32)) -> Brush {
        let stops: Vec<D2D1_GRADIENT_STOP> = stops
            .iter()
            .map(|&(position, color)| D2D1_GRADIENT_STOP {
                position,
                color: color.d2d(),
            })
            .collect();
        unsafe {
            let collection = self
                .context
                .CreateGradientStopCollection(
                    &stops,
                    D2D1_COLOR_SPACE_SRGB,
                    D2D1_COLOR_SPACE_SRGB,
                    D2D1_BUFFER_PRECISION_8BPC_UNORM_SRGB,
                    D2D1_EXTEND_MODE_CLAMP,
                    D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED,
                )
                .expect("gradient stops");
            let properties = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: point(start.0, start.1),
                endPoint: point(end.0, end.1),
            };
            let brush = self
                .context
                .CreateLinearGradientBrush(&properties, None, &collection)
                .expect("a gradient brush");
            Brush(brush.into())
        }
    }

    pub fn fill_path_with(&mut self, path: &Path, brush: &Brush) {
        unsafe { self.context.FillGeometry(&path.0, &brush.0, None) };
    }

    pub fn stroke_path_with(&mut self, path: &Path, brush: &Brush, width: f32, stroke: Stroke) {
        let style = self.stroke_style(stroke);
        unsafe { self.context.DrawGeometry(&path.0, &brush.0, width, style.as_ref()) };
    }

    pub fn path(&self) -> PathBuilder {
        unsafe {
            let geometry = self.graphics.d2d_factory.CreatePathGeometry().expect("a path geometry");
            let sink = geometry.Open().expect("an open path");
            PathBuilder {
                geometry: geometry.into(),
                sink,
                open: false,
            }
        }
    }

    pub fn fill_path(&mut self, path: &Path, color: Color) {
        unsafe { self.context.FillGeometry(&path.0, &self.brush(color), None) };
    }

    pub fn stroke_path(&mut self, path: &Path, color: Color, width: f32, stroke: Stroke) {
        let style = self.stroke_style(stroke);
        unsafe {
            self.context
                .DrawGeometry(&path.0, &self.brush(color), width, style.as_ref())
        };
    }

    fn layout(&self, text: &str, style: &TextStyle) -> IDWriteTextLayout {
        self.layout_in(text, style, 0.0, 0.0, false)
    }

    /// A layout `width` × `height` (0 × 0: as wide and high as the text), its lines `centred` vertically or at the top.
    fn layout_in(&self, text: &str, style: &TextStyle, width: f32, height: f32, centred: bool) -> IDWriteTextLayout {
        unsafe {
            let format = self
                .graphics
                .dwrite
                .CreateTextFormat(
                    &HSTRING::from(style.family),
                    None,
                    style.weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    style.size,
                    &HSTRING::from(crate::localization::current()),
                )
                .expect("a text format");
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
            let wide: Vec<u16> = text.encode_utf16().collect();
            self.graphics
                .dwrite
                .CreateTextLayout(&wide, &format, width, height)
                .expect("a text layout")
        }
    }

    /// The text's width and height (Win2D's CanvasTextLayout.LayoutBounds).
    pub fn measure(&self, text: &str, style: &TextStyle) -> (f32, f32) {
        let layout = self.layout(text, style);
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { _ = layout.GetMetrics(&mut metrics) };
        (metrics.widthIncludingTrailingWhitespace, metrics.height)
    }

    /// Draws `text` with its top-left (or, for trailing/centred alignment, its anchor) at `x`, `y`.
    pub fn text(&mut self, text: &str, x: f32, y: f32, style: &TextStyle, color: Color) {
        let layout = self.layout(text, style);
        unsafe {
            self.context.DrawTextLayout(
                point(x, y),
                &layout,
                &self.brush(color),
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
    }

    /// Draws `text` centred in a rectangle and clipped to it (Win2D's DrawText into a Rect, with a format centred both
    /// ways and the Clip option).
    #[allow(clippy::too_many_arguments)]
    pub fn text_in(&mut self, text: &str, x: f32, y: f32, width: f32, height: f32, style: &TextStyle, color: Color) {
        let style = TextStyle {
            alignment: DWRITE_TEXT_ALIGNMENT_CENTER,
            ..*style
        };
        let layout = self.layout_in(text, &style, width, height, true);
        let options = D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP;
        unsafe {
            self.context
                .DrawTextLayout(point(x, y), &layout, &self.brush(color), options)
        };
    }

    /// Clips drawing to a rectangle until the closure returns.
    pub fn clipped(&mut self, x: f32, y: f32, width: f32, height: f32, draw: impl FnOnce(&mut Self)) {
        unsafe {
            self.context
                .PushAxisAlignedClip(&rect(x, y, width, height), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE)
        };
        draw(self);
        unsafe { self.context.PopAxisAlignedClip() };
    }

    /// Rounded rectangles (x, y, width, height) as one shape (Win2D's CanvasGeometry.CreateGroup, whose alternate fill
    /// leaves empty where two overlap).
    pub fn rounded_rects(&self, rects: &[(f32, f32, f32, f32)], radius: f32) -> Path {
        let factory = &self.graphics.d2d_factory;
        let geometries: Vec<Option<ID2D1Geometry>> = rects
            .iter()
            .map(|&(x, y, w, h)| {
                let rounded = D2D1_ROUNDED_RECT {
                    rect: rect(x, y, w, h),
                    radiusX: radius,
                    radiusY: radius,
                };
                unsafe { factory.CreateRoundedRectangleGeometry(&rounded) }
                    .ok()
                    .map(Into::into)
            })
            .collect();
        let group = unsafe { factory.CreateGeometryGroup(D2D1_FILL_MODE_ALTERNATE, &geometries) };
        Path(group.expect("a geometry group").into())
    }

    /// Records what `draw` paints, to draw it later, once or more (Win2D's CanvasCommandList).
    pub fn record(&self, draw: impl FnOnce(&mut Painter)) -> Picture {
        unsafe {
            let context = self
                .graphics
                .d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .expect("a device context");
            let list = context.CreateCommandList().expect("a command list");
            let (mut dpi_x, mut dpi_y) = (96.0, 96.0);
            self.context.GetDpi(&mut dpi_x, &mut dpi_y);
            context.SetDpi(dpi_x, dpi_y);
            context.SetTarget(&list);
            context.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            context.BeginDraw();
            draw(&mut Painter {
                context: &context,
                graphics: self.graphics,
            });
            _ = context.EndDraw(None, None);
            _ = list.Close();
            Picture(list)
        }
    }

    pub fn draw_picture(&mut self, picture: &Picture) {
        let mode = D2D1_COMPOSITE_MODE_SOURCE_OVER;
        unsafe {
            self.context
                .DrawImage(&picture.0, None, None, D2D1_INTERPOLATION_MODE_LINEAR, mode)
        };
    }

    /// The picture blurred by `blur` (a standard deviation, in DIPs) and faded to `opacity`: the glow a light casts
    /// around it (Win2D's GaussianBlurEffect with a soft border, under an OpacityEffect).
    pub fn draw_glow(&mut self, picture: &Picture, blur: f32, opacity: f32) {
        let draw = || -> Result<()> {
            unsafe {
                let blurred: ID2D1Effect = self.context.CreateEffect(&CLSID_D2D1GaussianBlur)?;
                blurred.SetInput(0, &picture.0, true);
                let deviation = D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32;
                blurred.SetValue(deviation, D2D1_PROPERTY_TYPE_FLOAT, &blur.to_le_bytes())?;
                let faded: ID2D1Effect = self.context.CreateEffect(&CLSID_D2D1Opacity)?;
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
        if let Err(error) = draw() {
            log::warn!("A glow could not be drawn: {error}");
        }
    }
}

/// A recorded drawing ([`Painter::record`]).
pub struct Picture(ID2D1CommandList);

/// How a stroke's ends and corners look: Win2D's default (flat ends, mitred corners) or rounded; or dashed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stroke {
    Plain,
    RoundJoin,
    RoundCaps,
    Dash,
}

pub struct Brush(ID2D1Brush);

pub struct Path(ID2D1Geometry);

pub struct PathBuilder {
    geometry: ID2D1PathGeometry,
    sink: ID2D1GeometrySink,
    open: bool,
}

impl PathBuilder {
    pub fn begin(self, x: f32, y: f32, filled: bool) -> Self {
        let begin = if filled {
            D2D1_FIGURE_BEGIN_FILLED
        } else {
            D2D1_FIGURE_BEGIN_HOLLOW
        };
        unsafe { self.sink.BeginFigure(point(x, y), begin) };
        Self { open: true, ..self }
    }

    pub fn line_to(self, x: f32, y: f32) -> Self {
        unsafe { self.sink.AddLine(point(x, y)) };
        self
    }

    pub fn quad_to(self, control: (f32, f32), end: (f32, f32)) -> Self {
        let bezier = D2D1_QUADRATIC_BEZIER_SEGMENT {
            point1: point(control.0, control.1),
            point2: point(end.0, end.1),
        };
        unsafe { self.sink.AddQuadraticBezier(&bezier) };
        self
    }

    /// An arc of a circle to `x`, `y` (Win2D's AddArc with an end point).
    pub fn arc_to(self, x: f32, y: f32, radius: f32, clockwise: bool, large: bool) -> Self {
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
        unsafe { self.sink.AddArc(&arc) };
        self
    }

    pub fn end(self, closed: bool) -> Self {
        unsafe {
            self.sink.EndFigure(if closed {
                D2D1_FIGURE_END_CLOSED
            } else {
                D2D1_FIGURE_END_OPEN
            })
        };
        Self { open: false, ..self }
    }

    pub fn build(self) -> Path {
        let builder = if self.open { self.end(false) } else { self };
        unsafe { _ = builder.sink.Close() };
        Path(builder.geometry.cast().expect("a geometry"))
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
