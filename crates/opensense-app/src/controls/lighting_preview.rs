//! The Lighting page's still previews: a light bar seen from the front and the lid with its lit logo, as they will look
//! (C#'s `LightBarPreview`, `LogoPreview` and `LightingColors`). What they show comes from [`LightLook`].

use opensense_contract::hardware::RgbColor;
use opensense_contract::lighting::LightingEffect;

use super::canvas::{Color, Drawing, Painter, Palette, Stroke};
use crate::format::temperature_scale::lerp;
use crate::viewmodels::lighting::LightingViewModel;

/// What a light is set to, as the previews draw it.
#[derive(Clone, Debug, PartialEq)]
pub struct LightLook {
    /// The zones' switches and colours.
    pub zones: Vec<(bool, Color)>,
    pub is_static: bool,
    pub effect: LightingEffect,
    pub effect_uses_color: bool,
    /// The effect shows the colour chosen (not random ones).
    pub effect_color_chosen: bool,
    pub effect_color: Color,
    /// 0..1.
    pub brightness: f64,
}

impl LightLook {
    pub fn of(vm: &LightingViewModel) -> Self {
        Self {
            zones: vm.zones.iter().map(|z| (z.on, color(z.color))).collect(),
            is_static: vm.is_static(),
            effect: vm.effect(),
            effect_uses_color: vm.effect_uses_color(),
            effect_color_chosen: vm.effect_color_chosen(),
            effect_color: color(vm.effect_color),
            brightness: vm.brightness_fraction(),
        }
    }

    /// Colours of the effect's own choosing (Neon, Wave, random colours): the rainbow.
    pub fn rainbow(&self) -> bool {
        !self.is_static && (!self.effect_uses_color || !self.effect_color_chosen)
    }
}

pub fn color(rgb: RgbColor) -> Color {
    Color::rgb(rgb.r, rgb.g, rgb.b)
}

/// The rainbow the firmware's Neon and Wave run through, at `t` (0..1, wrapping).
pub fn hue(t: f64) -> Color {
    let h = (t % 1.0 + 1.0) % 1.0 * 6.0;
    let x = (255.0 * (1.0 - (h % 2.0 - 1.0).abs())) as u8;
    match h as i32 {
        0 => Color::rgb(255, x, 0),
        1 => Color::rgb(x, 255, 0),
        2 => Color::rgb(0, 255, x),
        3 => Color::rgb(0, x, 255),
        4 => Color::rgb(x, 0, 255),
        _ => Color::rgb(255, 0, x),
    }
}

/// An unlit LED.
pub fn unlit(palette: &Palette) -> Color {
    if palette.light {
        Color::argb(0x26, 0, 0, 0)
    } else {
        Color::argb(0x24, 0xFF, 0xFF, 0xFF)
    }
}

/// The rim of a colour button: WinUI's AccentControlElevationBorderBrush (the on-accent strokes, darker along the foot)
/// in a 1 px border; none while the button is disabled.
#[derive(Clone, Debug, PartialEq)]
pub struct ColorRim {
    pub radius: f32,
    pub enabled: bool,
}

impl Drawing for ColorRim {
    fn draw(&self, painter: &mut Painter, w: f32, h: f32, palette: &Palette) {
        if !self.enabled || w < 1.0 || h < 1.0 {
            return;
        }
        let rest = Color::argb(0x14, 0xFF, 0xFF, 0xFF);
        let foot = if palette.light {
            Color::argb(0x66, 0, 0, 0)
        } else {
            Color::argb(0x23, 0, 0, 0)
        };
        // A 3 px gradient from the bottom edge up, mirrored from the brush's top-down one.
        let brush = painter.linear_gradient(&[(0.33, foot), (1.0, rest)], (0.0, h), (0.0, h - 3.0));
        let rim = painter.rounded_rects(&[(0.5, 0.5, w - 1.0, h - 1.0)], (self.radius - 0.5).max(0.0));
        painter.stroke_path_with(&rim, &brush, 1.0, Stroke::Plain);
    }
}

/// A light bar's zones side by side.
#[derive(Clone, Debug, PartialEq)]
pub struct LightBarPicture(pub LightLook);

/// Segments drawn per zone, so effects that move along the bar show their gradient.
const SEGMENTS_PER_ZONE: usize = 6;

impl Drawing for LightBarPicture {
    fn draw(&self, painter: &mut Painter, w: f32, h: f32, palette: &Palette) {
        let (w, h) = (f64::from(w), f64::from(h));
        let width = (w * 0.9).min(h * 8.0);
        let height = (h * 0.28).min(width / 14.0);
        let left = (w - width) / 2.0;
        let top = (h - height) / 2.0;
        let zones = self.0.zones.len().max(1);
        let segments = zones * SEGMENTS_PER_ZONE;
        let gap = height * 0.18;
        let segment = (width - gap * (zones - 1) as f64) / segments as f64;

        let bar = painter.record(|p| {
            for i in 0..segments {
                let zone = i / SEGMENTS_PER_ZONE;
                let x = left + i as f64 * segment + zone as f64 * gap;
                let color = self.segment_color(zone, (i as f64 + 0.5) / segments as f64, palette);
                let radius = (height * 0.3) as f32;
                p.fill_rounded_rect(
                    x as f32,
                    top as f32,
                    (segment + 0.6) as f32,
                    height as f32,
                    radius,
                    color,
                );
            }
        });
        // The bar lights the surface under it; draw the glow, then the bar.
        painter.draw_glow(&bar, (height * 1.2) as f32, if palette.light { 0.45 } else { 0.9 });
        painter.draw_picture(&bar);
    }
}

impl LightBarPicture {
    /// Colour at `along` (0..1 from the bar's left end), in `zone`.
    fn segment_color(&self, zone: usize, along: f64, palette: &Palette) -> Color {
        let look = &self.0;
        let off = unlit(palette);
        let brightness = look.brightness;
        if brightness <= 0.0 {
            return off;
        }
        let color = if look.is_static {
            match look.zones.get(zone) {
                Some(&(true, color)) => color,
                _ => return off,
            }
        } else if look.rainbow() {
            // Neon, Wave and the Infinity Mirror's own effects choose their colours (and some pick random ones).
            hue(along)
        } else if look.effect == LightingEffect::Meteor {
            let fade = 1.0 - (along * 1.6 - (along * 1.6).floor());
            return lerp(off, look.effect_color, (0.35 + 0.65 * brightness) * fade * fade);
        } else {
            look.effect_color
        };
        lerp(off, color, 0.35 + 0.65 * brightness)
    }
}

/// The laptop's lid with its lit logo (a plain emblem, not Acer's).
#[derive(Clone, Debug, PartialEq)]
pub struct LogoPicture(pub LightLook);

impl Drawing for LogoPicture {
    fn draw(&self, painter: &mut Painter, w: f32, h: f32, palette: &Palette) {
        let look = &self.0;
        // The lid: a wide rounded panel.
        let lid_height = h * 0.92;
        let lid_width = (w * 0.8).min(lid_height * 1.55);
        let (lid_x, lid_y) = ((w - lid_width) / 2.0, (h - lid_height) / 2.0);
        let lid_color = if palette.light {
            Color::argb(0x14, 0, 0, 0)
        } else {
            Color::argb(0x14, 0xFF, 0xFF, 0xFF)
        };
        painter.fill_rounded_rect(lid_x, lid_y, lid_width, lid_height, lid_height * 0.06, lid_color);

        // The emblem: a chevron over a bar, centred on the lid.
        let scale = lid_height * 0.34;
        let (cx, cy) = (lid_x + lid_width / 2.0, lid_y + lid_height / 2.0);
        let at = |x: f32, y: f32| (cx + x * scale, cy + y * scale);
        let mut path = painter.path();
        for figure in [
            &[
                (-1.0, -0.55),
                (0.0, 0.35),
                (1.0, -0.55),
                (0.62, -0.55),
                (0.0, 0.02),
                (-0.62, -0.55),
            ][..],
            &[(-0.34, 0.5), (0.34, 0.5), (0.26, 0.64), (-0.26, 0.64)][..],
        ] {
            let (x, y) = at(figure[0].0, figure[0].1);
            path = path.begin(x, y, true);
            for &(px, py) in &figure[1..] {
                let (x, y) = at(px, py);
                path = path.line_to(x, y);
            }
            path = path.end(true);
        }
        let emblem = path.build();

        let off = if palette.light {
            Color::argb(0x30, 0, 0, 0)
        } else {
            Color::argb(0x30, 0xFF, 0xFF, 0xFF)
        };
        let lit = |color: Color| {
            if look.brightness <= 0.0 || color == off {
                off
            } else {
                lerp(off, color, 0.35 + 0.65 * look.brightness)
            }
        };
        let (start, end) = ((cx - scale, cy), (cx + scale, cy));
        let picture = painter.record(|p| {
            if look.rainbow() && look.brightness > 0.0 {
                let stops: Vec<(f32, Color)> = (0..7).map(|i| (i as f32 / 6.0, lit(hue(f64::from(i) / 6.0)))).collect();
                let brush = p.linear_gradient(&stops, start, end);
                p.fill_path_with(&emblem, &brush);
            } else if look.is_static && look.zones.len() > 1 {
                // A logo of several LEDs (Darfon's cover logo): their colours side by side.
                let count = look.zones.len() as f32;
                let stops: Vec<(f32, Color)> = look
                    .zones
                    .iter()
                    .enumerate()
                    .map(|(i, &(on, color))| ((i as f32 + 0.5) / count, lit(if on { color } else { off })))
                    .collect();
                let brush = p.linear_gradient(&stops, start, end);
                p.fill_path_with(&emblem, &brush);
            } else {
                let base = if look.is_static {
                    match look.zones.first() {
                        Some(&(true, color)) => color,
                        _ => off,
                    }
                } else {
                    look.effect_color
                };
                p.fill_path(&emblem, lit(base));
            }
        });
        painter.draw_glow(&picture, scale * 0.22, if palette.light { 0.4 } else { 0.85 });
        painter.draw_picture(&picture);
    }
}
