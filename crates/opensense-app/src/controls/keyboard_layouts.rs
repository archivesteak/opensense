//! A laptop keyboard's keys as the lighting previews draw them (`assets/Layouts/*.json`, compiled in).

use std::collections::HashSet;
use std::sync::OnceLock;

use opensense_contract::lighting::KeyboardLayout;

/// A rectangle in key units (x, y, width, height).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn right(&self) -> f64 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }

    /// The smallest rectangle holding both (Windows.Foundation.Rect.Union).
    pub fn union(&self, other: &Rect) -> Rect {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Rect {
            x,
            y,
            width: self.right().max(other.right()) - x,
            height: self.bottom().max(other.bottom()) - y,
        }
    }

    pub fn contains(&self, (px, py): (f64, f64)) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }
}

/// A key: its code, its legend and where it is (the Enter of ISO and JIS takes two rectangles).
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutKey {
    pub code: String,
    pub legend: String,
    pub rects: Vec<Rect>,
}

impl LayoutKey {
    pub fn bounds(&self) -> Rect {
        self.rects[1..].iter().fold(self.rects[0], |a, b| a.union(b))
    }
}

pub struct KeyLayout {
    pub keys: Vec<LayoutKey>,
}

/// The layout's keys, read once.
pub fn get(kind: KeyboardLayout) -> &'static KeyLayout {
    static LAYOUTS: OnceLock<[KeyLayout; 3]> = OnceLock::new();
    let layouts = LAYOUTS.get_or_init(|| {
        [
            parse(include_str!("../../assets/Layouts/ansi.json")),
            parse(include_str!("../../assets/Layouts/iso.json")),
            parse(include_str!("../../assets/Layouts/jis.json")),
        ]
    });
    match kind {
        KeyboardLayout::Ansi => &layouts[0],
        KeyboardLayout::Iso => &layouts[1],
        KeyboardLayout::Jis => &layouts[2],
    }
}

/// Whether a key sits on any of the layouts (keys that sit on none, like Power, are drawn in a row of their own).
pub fn on_any_layout(code: &str) -> bool {
    static CODES: OnceLock<HashSet<String>> = OnceLock::new();
    CODES
        .get_or_init(|| {
            [KeyboardLayout::Ansi, KeyboardLayout::Iso, KeyboardLayout::Jis]
                .iter()
                .flat_map(|&l| get(l).keys.iter().map(|k| k.code.clone()))
                .collect()
        })
        .contains(code)
}

fn parse(json: &str) -> KeyLayout {
    let root: serde_json::Value = serde_json::from_str(json).expect("a built-in keyboard layout");
    let keys = root["keys"]
        .as_array()
        .expect("the layout's keys")
        .iter()
        .map(|key| LayoutKey {
            code: key["code"].as_str().unwrap_or_default().to_owned(),
            legend: key["legend"].as_str().unwrap_or_default().to_owned(),
            rects: key["rects"]
                .as_array()
                .expect("a key's rectangles")
                .iter()
                .map(|r| {
                    let n = |i: usize| r[i].as_f64().unwrap_or_default();
                    Rect {
                        x: n(0),
                        y: n(1),
                        width: n(2),
                        height: n(3),
                    }
                })
                .collect(),
        })
        .collect();
    KeyLayout { keys }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_parse() {
        for kind in [KeyboardLayout::Ansi, KeyboardLayout::Iso, KeyboardLayout::Jis] {
            let layout = get(kind);
            assert!(layout.keys.len() > 80, "{kind:?}");
            assert!(layout.keys.iter().all(|k| !k.rects.is_empty()));
        }
        assert!(on_any_layout("KeyW"));
        assert!(!on_any_layout("Power"));
    }
}
