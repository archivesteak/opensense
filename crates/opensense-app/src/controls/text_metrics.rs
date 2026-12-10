//! How wide WinUI draws a line of text, for layouts that change with it (an info bar's row or column).

use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory,
    IDWriteFactory,
};
use windows_core::{HSTRING, w};

thread_local! {
    static FACTORY: Option<IDWriteFactory> = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok() };
}

/// The width of `text` on one line, in WinUI's text font (Segoe UI Variable) at `size` DIPs.
pub fn text_width(text: &str, size: f64, semibold: bool) -> f64 {
    if text.is_empty() {
        return 0.0;
    }
    FACTORY.with(|factory| {
        let Some(factory) = factory else { return 0.0 };
        let weight = if semibold {
            DWRITE_FONT_WEIGHT_SEMI_BOLD
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        };
        unsafe {
            let Ok(format) = factory.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size as f32,
                &HSTRING::from(crate::localization::current()),
            ) else {
                return 0.0;
            };
            _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let wide: Vec<u16> = text.encode_utf16().collect();
            let Ok(layout) = factory.CreateTextLayout(&wide, &format, f32::MAX, f32::MAX) else {
                return 0.0;
            };
            let mut metrics = DWRITE_TEXT_METRICS::default();
            _ = layout.GetMetrics(&mut metrics);
            f64::from(metrics.widthIncludingTrailingWhitespace)
        }
    })
}
