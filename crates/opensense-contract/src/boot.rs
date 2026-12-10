//! The custom boot logo: what the firmware's decoder takes, as read from a picture's header, and Acer's rules. Pure.

use serde::{Deserialize, Serialize};

use crate::wire::{base64_bytes_opt, wire_enum};

wire_enum! {
    pub enum BootLogoFormat {
        Gif,
        Jpeg,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct PixelSize {
    pub width: i32,
    pub height: i32,
}

impl PixelSize {
    pub const fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }
}

/// A picture's format, size and colour depth, read from its header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BootLogoImage {
    pub format: BootLogoFormat,
    pub width: i32,
    pub height: i32,
    pub bits_per_pixel: i32,
    /// The firmware's decoder takes it (AN515-57 V1.17, Insyde's decoder). Its JPEG decoder knows only baseline JPEGs
    /// (SOF0) of 8 bits with 1 or 3 components, each sampled 1, 2 or 4 times per block and 10 at most in all, 8-bit
    /// quantization tables and Huffman tables 0 and 1, and a single scan of all components with ids 0-3; it turns down
    /// progressive, extended and arithmetic-coded ones. It also reads markers to the end of the file and keeps the last
    /// frame, tables and scan it finds, so nothing may follow the scan: no second scan, no picture appended after the
    /// end (as phones add previews). GIFs are always fine.
    pub baseline: bool,
}

impl BootLogoImage {
    pub const fn new(format: BootLogoFormat, width: i32, height: i32, bits_per_pixel: i32) -> Self {
        Self {
            format,
            width,
            height,
            bits_per_pixel,
            baseline: true,
        }
    }

    /// The name the firmware looks for in `\EFI\OEM`.
    pub fn file_name(&self) -> &'static str {
        Self::file_name_for(self.format)
    }

    pub fn file_name_for(format: BootLogoFormat) -> &'static str {
        match format {
            BootLogoFormat::Gif => "AcerLogo.gif",
            BootLogoFormat::Jpeg => "AcerLogo.jpg",
        }
    }

    /// `None` unless `data` starts like a GIF or a JPEG with a frame header.
    pub fn read(data: &[u8]) -> Option<BootLogoImage> {
        Self::read_gif(data).or_else(|| Self::read_jpeg(data))
    }

    fn read_gif(data: &[u8]) -> Option<BootLogoImage> {
        if data.len() < 13 || !(data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
            return None;
        }
        let width = u16::from_le_bytes([data[6], data[7]]) as i32;
        let height = u16::from_le_bytes([data[8], data[9]]) as i32;
        // Every pixel is an index into a palette of at most 256 colours.
        (width > 0 && height > 0).then(|| BootLogoImage::new(BootLogoFormat::Gif, width, height, 8))
    }

    /// The frame header's size and depth, and whether the firmware decodes it; `None` without a frame header before the
    /// image data. A JPEG whose structure breaks after its frame header counts as one the firmware can't decode.
    fn read_jpeg(data: &[u8]) -> Option<BootLogoImage> {
        if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
            return None;
        }
        let undecodable = |image: Option<BootLogoImage>| image.map(|i| BootLogoImage { baseline: false, ..i });
        let mut image: Option<BootLogoImage> = None;
        let mut components = 0usize;
        let mut decodable = true;
        let mut i = 2;
        while i + 4 <= data.len() {
            if data[i] != 0xFF {
                return undecodable(image);
            }
            let marker = data[i + 1];
            if marker == 0xFF {
                i += 1; // fill byte
                continue;
            }
            if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
                i += 2; // markers without a length
                continue;
            }
            if marker == 0xD9 {
                return undecodable(image); // the image ends before its data
            }
            let length = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
            if length < 2 || i + 2 + length > data.len() {
                return undecodable(image);
            }
            let segment = &data[i + 4..i + 2 + length];
            if marker == 0xDA {
                return image.map(|img| BootLogoImage {
                    baseline: decodable && scan_fits(segment, components) && only_coded_data(&data[i + 2 + length..]),
                    ..img
                });
            }
            if is_frame_header(marker) {
                if image.is_some() {
                    decodable = false; // a second frame header: the firmware would take that one
                } else {
                    if length < 8 {
                        return None;
                    }
                    let precision = segment[0] as i32;
                    let height = u16::from_be_bytes([segment[1], segment[2]]) as i32;
                    let width = u16::from_be_bytes([segment[3], segment[4]]) as i32;
                    components = segment[5] as usize;
                    if width == 0 || height == 0 || components == 0 {
                        return None;
                    }
                    image = Some(BootLogoImage::new(
                        BootLogoFormat::Jpeg,
                        width,
                        height,
                        precision * components as i32,
                    ));
                    decodable &= marker == 0xC0
                        && precision == 8
                        && (components == 1 || components == 3)
                        && segment.len() - 6 >= 3 * components
                        && sampling_fits(&segment[6..6 + 3 * components]);
                }
            } else if marker == 0xDB {
                decodable &= quantization_fits(segment);
            } else if marker == 0xC4 {
                decodable &= huffman_fits(segment);
            }
            i += 2 + length;
        }
        undecodable(image) // no image data
    }
}

/// SOF0-SOF15, except DHT (C4), JPG (C8) and DAC (CC), which share the range.
fn is_frame_header(marker: u8) -> bool {
    (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC)
}

/// DQT: tables of 8-bit values (65 bytes each), numbered 0-3.
fn quantization_fits(segment: &[u8]) -> bool {
    if segment.is_empty() || !segment.len().is_multiple_of(65) {
        return false;
    }
    segment
        .chunks(65)
        .all(|table| table[0] >> 4 == 0 && table[0] & 0xF <= 3)
}

/// DHT: DC and AC tables numbered 0 or 1, each 16 code counts and at most 256 values.
fn huffman_fits(segment: &[u8]) -> bool {
    let mut t = 0;
    while t < segment.len() {
        if t + 17 > segment.len() || segment[t] >> 4 > 1 || segment[t] & 0xF > 1 {
            return false;
        }
        let values: usize = segment[t + 1..t + 17].iter().map(|&c| c as usize).sum();
        if values > 256 {
            return false;
        }
        t += 17 + values;
    }
    t == segment.len()
}

/// SOS: all the frame's components in one scan (ids 0-3, Huffman tables 0 or 1), over the whole spectrum without
/// successive approximation (Ss 0, Se 63, Ah and Al 0).
fn scan_fits(segment: &[u8], components: usize) -> bool {
    if segment.is_empty() || segment[0] as usize != components || segment.len() != 1 + 2 * components + 3 {
        return false;
    }
    for c in 0..components {
        let tables = segment[2 + 2 * c];
        if segment[1 + 2 * c] > 3 || tables >> 4 > 1 || tables & 0xF > 1 {
            return false;
        }
    }
    let n = segment.len();
    segment[n - 3] == 0 && segment[n - 2] == 63 && segment[n - 1] == 0
}

/// What follows the scan's header holds no marker but restarts and the end (FF only before 00, fill bytes, RSTn or
/// EOI), up to the end of the file.
fn only_coded_data(rest: &[u8]) -> bool {
    rest.windows(2)
        .all(|w| w[0] != 0xFF || matches!(w[1], 0x00 | 0xFF | 0xD9 | 0xD0..=0xD7))
}

/// The frame header's components (id, sampling, table; three bytes each): the firmware wants each one's horizontal ×
/// vertical sampling to be 1, 2 or 4, and 10 at most for all of them.
fn sampling_fits(components: &[u8]) -> bool {
    if components.is_empty() || !components.len().is_multiple_of(3) {
        return false;
    }
    let mut total = 0;
    for c in components.chunks(3) {
        let blocks = (c[1] >> 4) as i32 * (c[1] & 0xF) as i32;
        if !matches!(blocks, 1 | 2 | 4) {
            return false;
        }
        total += blocks;
    }
    total <= 10
}

wire_enum! {
    #[derive(Default)]
    pub enum BootLogoProblem {
        #[default]
        None,
        /// Neither a GIF nor a JPEG.
        NotGifOrJpeg,
        /// More than [`rules::MAX_BYTES`].
        FileTooLarge,
        /// Wider or taller than [`rules::max_size`].
        TooManyPixels,
        /// 32 bits per pixel or more (e.g. a CMYK JPEG).
        ColorDepth,
        /// A JPEG the firmware can't decode, e.g. a progressive one (see [`BootLogoImage::baseline`]).
        NotBaseline,
    }
}

/// What Acer's software accepts as a boot logo.
pub mod rules {
    use super::{BootLogoImage, BootLogoProblem, PixelSize};

    pub const MAX_BYTES: usize = 35_000_000;

    pub const MAX_BITS_PER_PIXEL: i32 = 31;

    /// At most 40 % of the internal screen's width and height.
    pub fn max_size(screen: PixelSize) -> PixelSize {
        PixelSize::new(screen.width * 2 / 5, screen.height * 2 / 5)
    }

    /// `screen`: the internal screen's native resolution; the size isn't checked when it is unknown.
    pub fn check(data: &[u8], screen: Option<PixelSize>) -> (BootLogoProblem, Option<BootLogoImage>) {
        let Some(image) = BootLogoImage::read(data) else {
            return (BootLogoProblem::NotGifOrJpeg, None);
        };
        let problem = if data.len() > MAX_BYTES {
            BootLogoProblem::FileTooLarge
        } else if screen
            .map(max_size)
            .is_some_and(|max| image.width > max.width || image.height > max.height)
        {
            BootLogoProblem::TooManyPixels
        } else if image.bits_per_pixel > MAX_BITS_PER_PIXEL {
            BootLogoProblem::ColorDepth
        } else if !image.baseline {
            BootLogoProblem::NotBaseline
        } else {
            BootLogoProblem::None
        };
        (problem, Some(image))
    }
}

wire_enum! {
    pub enum BootLogoResult {
        Done,
        /// This laptop has no custom boot logo, or the EFI system partition wasn't found.
        Unsupported,
        NotGifOrJpeg,
        FileTooLarge,
        TooManyPixels,
        ColorDepth,
        /// A JPEG the firmware can't decode (see [`BootLogoImage::baseline`]).
        NotBaseline,
        /// The internal screen's resolution couldn't be read (e.g. the lid is closed), so the size can't be checked.
        ScreenUnknown,
        /// Not enough free space on the EFI system partition.
        NoSpace,
        WriteFailed,
    }
}

/// The boot logo now in use, and the screen it must fit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct BootLogoState {
    /// A picture replaces Acer's logo.
    pub custom: bool,
    /// The custom picture's format.
    pub format: Option<BootLogoFormat>,
    /// The custom picture, unless it is larger than [`rules::MAX_BYTES`].
    #[serde(with = "base64_bytes_opt")]
    pub image: Option<Vec<u8>>,
    /// The internal screen's native resolution, when known.
    pub screen: Option<PixelSize>,
}
