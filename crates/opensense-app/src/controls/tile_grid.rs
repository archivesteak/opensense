//! Tiles in equal columns that fill the width, as many as fit (C#'s `TileGrid` panel). windows-reactor has no custom
//! panels, so the columns come from the page's width and the tiles go into a grid of that many star columns; rows take
//! the tallest tile's height.

use windows_reactor::{Border, Grid, GridLength, KeyedView, View, keyed};

pub const SPACING: f64 = 16.0;
pub const MAX_COLUMNS: usize = 4;

/// As many columns as fit, reduced (to no fewer than half) until the last row wastes the fewest cells: five tiles in
/// four columns' room become 3 + 2, not a single column.
pub fn columns(width: f64, count: usize, min_column_width: f64) -> usize {
    if count == 0 {
        return 1;
    }
    let fit = ((width + SPACING) / (min_column_width + SPACING)).floor().max(0.0) as usize;
    let most = fit.min(MAX_COLUMNS).clamp(1, count);
    let mut best = most;
    for columns in (most.div_ceil(2)..=most).rev() {
        if empty_cells(count, columns) < empty_cells(count, best) {
            best = columns;
        }
    }
    best
}

fn empty_cells(count: usize, columns: usize) -> usize {
    count.div_ceil(columns) * columns - count
}

/// The tiles (keyed, so each keeps its controls as others come and go) laid out for a content `width`.
pub fn view(tiles: Vec<(String, View)>, width: f64, min_column_width: f64) -> View {
    let count = tiles.len();
    let columns = columns(width, count, min_column_width);
    let rows = count.div_ceil(columns);
    let children: Vec<KeyedView> = tiles
        .into_iter()
        .enumerate()
        .map(|(i, (key, tile))| {
            let cell = Border::new()
                .grid_row((i / columns) as i32)
                .grid_column((i % columns) as i32)
                .content(tile);
            keyed(key, cell)
        })
        .collect();
    Grid::new()
        .columns(vec![GridLength::STAR; columns])
        .rows(vec![GridLength::Auto; rows])
        .column_spacing(SPACING)
        .row_spacing(SPACING)
        .keyed_children(children)
        .into()
}
