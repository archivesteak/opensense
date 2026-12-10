//! Tick marks on both sides of a horizontal slider, as WinUI draws them with TickPlacement Outside: windows-reactor
//! can't set a slider's tick frequency, and the app's two sliders need different ones (10 on 0–100, 1 on a speed).
//! The marks sit under the slider, where WinUI's tick bars would (under the thumb, beside the track).

use windows_reactor::*;

use crate::theme::Theme;

/// The slider's template: 32 high, 14 above and below the 4 px track; the tick bars 4 high, 4 away from the track.
const TEMPLATE_HEIGHT: f64 = 32.0;
const TOP_TICKS: f64 = 6.0;
const BOTTOM_TICKS: f64 = 22.0;
const TICK_LENGTH: f64 = 4.0;
/// The thumb's centre travels from half its width (18) in from either end.
const INSET: f64 = 9.0;

/// `slider` with a mark at each of its `intervals` + 1 steps.
pub fn with_ticks(slider: impl Into<View>, intervals: usize, theme: Theme) -> View {
    let intervals = intervals.max(1);
    let mut columns = vec![GridLength::Pixel(INSET)];
    columns.extend(std::iter::repeat_n(GridLength::STAR, intervals));
    columns.push(GridLength::Pixel(INSET));
    let mut marks: Vec<View> = Vec::new();
    for i in 0..=intervals {
        // Each mark on the left edge of its column, the last on the right edge of the last.
        let (column, alignment, margin) = if i < intervals {
            (i + 1, HorizontalAlignment::Left, Thickness::new(-0.5, 0.0, 0.0, 0.0))
        } else {
            (
                intervals,
                HorizontalAlignment::Right,
                Thickness::new(0.0, 0.0, -0.5, 0.0),
            )
        };
        for top in [TOP_TICKS, BOTTOM_TICKS] {
            marks.push(
                Border::new()
                    .grid_column(column as i32)
                    .width(1.0)
                    .height(TICK_LENGTH)
                    .horizontal_alignment(alignment)
                    .vertical_alignment(VerticalAlignment::Top)
                    .margin(Thickness::new(margin.left, top, margin.right, 0.0))
                    .background(theme.control_strong_fill())
                    .into(),
            );
        }
    }
    let ticks = Grid::new()
        .columns(columns)
        .height(TEMPLATE_HEIGHT)
        .vertical_alignment(VerticalAlignment::Bottom)
        .is_hit_test_visible(false)
        .children(marks);
    Grid::new().children((ticks, slider.into())).into()
}
