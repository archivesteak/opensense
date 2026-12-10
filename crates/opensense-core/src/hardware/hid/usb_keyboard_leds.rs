//! Which key each LED of a per-key keyboard lights, by product: LED n is the n-th name of the table ("." for none). Key
//! names are `LightingDeviceInfo::keys`'. Chicony keyboards number their LEDs in one order for all three layouts; Sunrex
//! ones by where the key sits in their matrix, with a table per product family.

use std::collections::BTreeMap;

use super::usb_keyboard_protocol::{CHICONY_VENDOR, SUNREX_VENDOR};

/// The keys and their LEDs; None for a keyboard without a table (it then has effects, no per-key colours).
pub fn for_keyboard(vendor_id: u16, product_id: u16) -> Option<BTreeMap<String, i32>> {
    table(vendor_id, product_id).map(parse)
}

fn table(vendor_id: u16, product_id: u16) -> Option<&'static str> {
    let family = product_id >> 4;
    let letter = product_id & 0xF;
    match (vendor_id, product_id) {
        (CHICONY_VENDOR, 0x0117) => Some(CHICONY_US),
        (CHICONY_VENDOR, 0x011A) => Some(CHICONY_UK),
        (CHICONY_VENDOR, 0x0119) => Some(CHICONY_JAPANESE),
        (SUNREX_VENDOR, 0x766A | 0x766E) => Some(SUNREX766_UK),
        (SUNREX_VENDOR, 0x766B) => Some(SUNREX766_JAPANESE),
        (SUNREX_VENDOR, 0x766C | 0x766D) => Some(SUNREX766_US),
        (SUNREX_VENDOR, 0x767A | 0x767D) => Some(SUNREX767_US),
        (SUNREX_VENDOR, 0x767B | 0x767E) => Some(SUNREX767_UK),
        (SUNREX_VENDOR, _) if matches!(family, 0x668 | 0x868) && (0xA..=0xE).contains(&letter) => Some(SUNREX668),
        (SUNREX_VENDOR, _) if matches!(family, 0x666 | 0x667 | 0x866 | 0x867) => match letter {
            0xA | 0xD => Some(SUNREX666_US),
            0xB | 0xE => Some(SUNREX666_UK),
            0xC => Some(SUNREX666_JAPANESE),
            _ => None,
        },
        _ => None,
    }
}

fn parse(table: &str) -> BTreeMap<String, i32> {
    let mut leds = BTreeMap::new();
    for (led, name) in table.split_whitespace().enumerate() {
        if name != "." {
            let previous = leds.insert(name.to_owned(), led as i32);
            debug_assert!(previous.is_none(), "{name} is named twice in a LED table");
        }
    }
    leds
}

// Chicony 0117 (US)
const CHICONY_US: &str = concat!(
    "ControlLeft ShiftLeft CapsLock Tab Backquote Escape Fn . . . Digit1 F1 MetaLeft Backslash . KeyQ ",
    "Digit2 F2 AltLeft KeyZ KeyA KeyW Digit3 F3 Space KeyX KeyS KeyE Digit4 F4 . KeyC KeyD KeyR Digit5 F5 ",
    ". KeyV KeyF KeyT Digit6 F6 . KeyB KeyG KeyY Digit7 F7 . KeyN KeyH KeyU Digit8 F8 . KeyM KeyJ KeyI ",
    "Digit9 F9 AltRight Comma KeyK KeyO Digit0 F10 . Period KeyL KeyP Minus F11 ContextMenu Slash ",
    "Semicolon BracketLeft Equal F12 ControlRight . Quote BracketRight Backspace PrintScreen ArrowLeft ",
    "ShiftRight Enter . . Insert ArrowUp . . . . Delete ArrowDown Pause Home Numpad7 Numpad1 Numpad4 ",
    "ArrowRight AudioVolumeMute AudioVolumeDown AudioVolumeUp PredatorSense Power Numpad0 Numpad2 Numpad5 ",
    "Numpad8 NumLock PageUp NumpadDecimal Numpad3 Numpad6 Numpad9 NumpadDivide PageDown NumpadEnter . ",
    "NumpadAdd NumpadSubtract NumpadMultiply .",
);

// Chicony 0119 (Japanese)
const CHICONY_JAPANESE: &str = concat!(
    "ControlLeft ShiftLeft CapsLock Tab Backquote Escape Fn . . . Digit1 F1 MetaLeft IntlYen . KeyQ ",
    "Digit2 F2 AltLeft KeyZ KeyA KeyW Digit3 F3 Space KeyX KeyS KeyE Digit4 F4 . KeyC KeyD KeyR Digit5 F5 ",
    ". KeyV KeyF KeyT Digit6 F6 . KeyB KeyG KeyY Digit7 F7 . KeyN KeyH KeyU Digit8 F8 . KeyM KeyJ KeyI ",
    "Digit9 F9 AltRight Comma KeyK KeyO Digit0 F10 NonConvert Period KeyL KeyP Minus F11 ContextMenu ",
    "Slash Semicolon BracketLeft Equal F12 ControlRight IntlRo Quote BracketRight Backspace PrintScreen ",
    "ArrowLeft ShiftRight Enter IntlHash Convert Insert ArrowUp . . . . Delete ArrowDown Pause Home ",
    "Numpad7 Numpad1 Numpad4 ArrowRight AudioVolumeMute AudioVolumeDown AudioVolumeUp PredatorSense Power ",
    "Numpad0 Numpad2 Numpad5 Numpad8 NumLock PageUp NumpadDecimal Numpad3 Numpad6 Numpad9 NumpadDivide ",
    "PageDown NumpadEnter . NumpadAdd NumpadSubtract NumpadMultiply .",
);

// Chicony 011A (UK)
const CHICONY_UK: &str = concat!(
    "ControlLeft ShiftLeft CapsLock Tab Backquote Escape Fn . . . Digit1 F1 MetaLeft IntlBackslash . KeyQ ",
    "Digit2 F2 AltLeft KeyZ KeyA KeyW Digit3 F3 Space KeyX KeyS KeyE Digit4 F4 . KeyC KeyD KeyR Digit5 F5 ",
    ". KeyV KeyF KeyT Digit6 F6 . KeyB KeyG KeyY Digit7 F7 . KeyN KeyH KeyU Digit8 F8 . KeyM KeyJ KeyI ",
    "Digit9 F9 AltRight Comma KeyK KeyO Digit0 F10 . Period KeyL KeyP Minus F11 ContextMenu Slash ",
    "Semicolon BracketLeft Equal F12 ControlRight . Quote BracketRight Backspace PrintScreen ArrowLeft ",
    "ShiftRight Enter IntlHash . Insert ArrowUp . . . . Delete ArrowDown Pause Home Numpad7 Numpad1 ",
    "Numpad4 ArrowRight AudioVolumeMute AudioVolumeDown AudioVolumeUp PredatorSense Power Numpad0 Numpad2 ",
    "Numpad5 Numpad8 NumLock PageUp NumpadDecimal Numpad3 Numpad6 Numpad9 NumpadDivide PageDown ",
    "NumpadEnter . NumpadAdd NumpadSubtract NumpadMultiply .",
);

// Sunrex 666A/D, 667A/D, 866A/D, 867A/D (US)
const SUNREX666_US: &str = concat!(
    "Escape Backquote Tab CapsLock ShiftLeft ControlLeft F1 Digit1 KeyQ KeyA . Fn F2 Digit2 KeyW KeyS ",
    "KeyZ MetaLeft F3 Digit3 KeyE KeyD KeyX AltLeft F4 Digit4 KeyR KeyF KeyC . F5 Digit5 KeyT KeyG KeyV . ",
    "F6 Digit6 KeyY KeyH KeyB Space F7 Digit7 KeyU KeyJ KeyN . F8 Digit8 KeyI KeyK KeyM . F9 Digit9 KeyO ",
    "KeyL Comma AltRight F10 Digit0 KeyP Semicolon Period ContextMenu F11 Minus BracketLeft Quote Slash . ",
    "F12 Equal BracketRight . . . PrintScreen . . . . ControlRight Insert . . . ShiftRight ArrowLeft ",
    "Delete Backspace Backslash Enter ArrowUp ArrowDown AudioVolumeDown PredatorSense Numpad7 Numpad4 ",
    "Numpad1 ArrowRight AudioVolumeUp NumLock Numpad8 Numpad5 Numpad2 Numpad0 AudioVolumeMute ",
    "NumpadDivide Numpad9 Numpad6 Numpad3 NumpadDecimal Power NumpadMultiply NumpadSubtract NumpadAdd . ",
    "NumpadEnter . . . . . .",
);

// Sunrex 666B/E, 667B/E, 866B/E, 867B/E (UK)
const SUNREX666_UK: &str = concat!(
    "Escape Backquote Tab CapsLock ShiftLeft ControlLeft F1 Digit1 KeyQ KeyA IntlBackslash Fn F2 Digit2 ",
    "KeyW KeyS KeyZ MetaLeft F3 Digit3 KeyE KeyD KeyX AltLeft F4 Digit4 KeyR KeyF KeyC . F5 Digit5 KeyT ",
    "KeyG KeyV . F6 Digit6 KeyY KeyH KeyB Space F7 Digit7 KeyU KeyJ KeyN . F8 Digit8 KeyI KeyK KeyM . F9 ",
    "Digit9 KeyO KeyL Comma AltRight F10 Digit0 KeyP Semicolon Period ContextMenu F11 Minus BracketLeft ",
    "Quote Slash . F12 Equal BracketRight . . . PrintScreen . . . . ControlRight Insert . . IntlHash ",
    "ShiftRight ArrowLeft Delete Backspace . Enter ArrowUp ArrowDown AudioVolumeDown PredatorSense ",
    "Numpad7 Numpad4 Numpad1 ArrowRight AudioVolumeUp NumLock Numpad8 Numpad5 Numpad2 Numpad0 ",
    "AudioVolumeMute NumpadDivide Numpad9 Numpad6 Numpad3 NumpadDecimal Power NumpadMultiply ",
    "NumpadSubtract NumpadAdd . NumpadEnter . . . . . .",
);

// Sunrex 666C, 667C, 866C, 867C (Japanese; its Convert key, LED 130, is past what the upload carries)
const SUNREX666_JAPANESE: &str = concat!(
    "Escape Backquote Tab CapsLock ShiftLeft ControlLeft F1 Digit1 KeyQ KeyA . Fn F2 Digit2 KeyW KeyS ",
    "KeyZ MetaLeft F3 Digit3 KeyE KeyD KeyX AltLeft F4 Digit4 KeyR KeyF KeyC NonConvert F5 Digit5 KeyT ",
    "KeyG KeyV . F6 Digit6 KeyY KeyH KeyB Space F7 Digit7 KeyU KeyJ KeyN . F8 Digit8 KeyI KeyK KeyM . F9 ",
    "Digit9 KeyO KeyL Comma AltRight F10 Digit0 KeyP Semicolon Period ContextMenu F11 Minus BracketLeft ",
    "Quote Slash . F12 Equal BracketRight . . . PrintScreen . . . IntlRo ControlRight Insert IntlYen . ",
    "IntlHash ShiftRight ArrowLeft Delete Backspace . Enter ArrowUp ArrowDown AudioVolumeDown ",
    "PredatorSense Numpad7 Numpad4 Numpad1 ArrowRight AudioVolumeUp NumLock Numpad8 Numpad5 Numpad2 ",
    "Numpad0 AudioVolumeMute NumpadDivide Numpad9 Numpad6 Numpad3 NumpadDecimal Power NumpadMultiply ",
    "NumpadSubtract NumpadAdd . NumpadEnter . . . . . .",
);

// Sunrex 668A-E, 868A-E (one table for every layout: a LED for each key any of them has)
const SUNREX668: &str = concat!(
    "Escape Backquote Tab CapsLock ShiftLeft ControlLeft F1 Digit1 KeyQ KeyA IntlBackslash Fn F2 Digit2 ",
    "KeyW KeyS KeyZ MetaLeft F3 Digit3 KeyE KeyD KeyX AltLeft F4 Digit4 KeyR KeyF KeyC NonConvert F5 ",
    "Digit5 KeyT KeyG KeyV . F6 Digit6 KeyY KeyH KeyB Space F7 Digit7 KeyU KeyJ KeyN . F8 Digit8 KeyI ",
    "KeyK KeyM Convert F9 Digit9 KeyO KeyL Comma AltRight F10 Digit0 KeyP Semicolon Period ContextMenu ",
    "F11 Minus BracketLeft Quote Slash . F12 Equal BracketRight . . . MyKey . . . IntlRo ControlRight ",
    "PrintScreen IntlYen . IntlHash ShiftRight ArrowLeft Delete Backspace Backslash Enter ArrowUp ",
    "ArrowDown MediaTrackPrevious PredatorSense Numpad7 Numpad4 Numpad1 ArrowRight MediaPlayPause NumLock ",
    "Numpad8 Numpad5 Numpad2 Numpad0 MediaTrackNext NumpadDivide Numpad9 Numpad6 Numpad3 NumpadDecimal ",
    "Power NumpadMultiply NumpadSubtract NumpadAdd . NumpadEnter . . . . . .",
);

// Sunrex 766A, 766E (UK)
const SUNREX766_UK: &str = concat!(
    "Escape Backquote Tab CapsLock ShiftLeft ControlLeft F1 Digit1 KeyQ KeyA IntlBackslash Fn F2 Digit2 ",
    "KeyW KeyS KeyZ MetaLeft F3 Digit3 KeyE KeyD KeyX AltLeft F4 Digit4 KeyR KeyF KeyC . F5 Digit5 KeyT ",
    "KeyG KeyV . F6 Digit6 KeyY KeyH KeyB Space F7 Digit7 KeyU KeyJ KeyN . F8 Digit8 KeyI KeyK KeyM . F9 ",
    "Digit9 KeyO KeyL Comma AltRight F10 Digit0 KeyP Semicolon Period ContextMenu F11 Minus BracketLeft ",
    "Quote Slash . F12 Equal BracketRight . . . PrintScreen . . . . ControlRight Insert . . IntlHash ",
    "ShiftRight ArrowLeft Delete Backspace . Enter ArrowUp ArrowDown Power PredatorSense AudioVolumeUp ",
    "AudioVolumeDown AudioVolumeMute ArrowRight . . . . . . . . . . . . . . . . . . . . . . . .",
);

// Sunrex 766B (Japanese)
const SUNREX766_JAPANESE: &str = concat!(
    "Escape Backquote Tab CapsLock ShiftLeft ControlLeft F1 Digit1 KeyQ KeyA . Fn F2 Digit2 KeyW KeyS ",
    "KeyZ MetaLeft F3 Digit3 KeyE KeyD KeyX AltLeft F4 Digit4 KeyR KeyF KeyC NonConvert F5 Digit5 KeyT ",
    "KeyG KeyV . F6 Digit6 KeyY KeyH KeyB Space F7 Digit7 KeyU KeyJ KeyN . F8 Digit8 KeyI KeyK KeyM ",
    "Convert F9 Digit9 KeyO KeyL Comma AltRight F10 Digit0 KeyP Semicolon Period ContextMenu F11 Minus ",
    "BracketLeft Quote Slash . F12 Equal BracketRight . . . PrintScreen . . . IntlRo ControlRight Insert ",
    "IntlYen . IntlHash ShiftRight ArrowLeft Delete Backspace . Enter ArrowUp ArrowDown Power ",
    "PredatorSense AudioVolumeUp AudioVolumeDown AudioVolumeMute ArrowRight . . . . . . . . . . . . . . . ",
    ". . . . . . . . .",
);

// Sunrex 766C, 766D (US)
const SUNREX766_US: &str = concat!(
    "Escape Backquote Tab CapsLock ShiftLeft ControlLeft F1 Digit1 KeyQ KeyA . Fn F2 Digit2 KeyW KeyS ",
    "KeyZ MetaLeft F3 Digit3 KeyE KeyD KeyX AltLeft F4 Digit4 KeyR KeyF KeyC . F5 Digit5 KeyT KeyG KeyV . ",
    "F6 Digit6 KeyY KeyH KeyB Space F7 Digit7 KeyU KeyJ KeyN . F8 Digit8 KeyI KeyK KeyM . F9 Digit9 KeyO ",
    "KeyL Comma AltRight F10 Digit0 KeyP Semicolon Period ContextMenu F11 Minus BracketLeft Quote Slash . ",
    "F12 Equal BracketRight . . . PrintScreen . . . . ControlRight Insert . . . ShiftRight ArrowLeft ",
    "Delete Backspace Backslash Enter ArrowUp ArrowDown Power PredatorSense AudioVolumeUp AudioVolumeDown ",
    "AudioVolumeMute ArrowRight . . . . . . . . . . . . . . . . . . . . . . . .",
);

// Sunrex 767A, 767D (US)
const SUNREX767_US: &str = concat!(
    "Escape Backquote Tab CapsLock ShiftLeft ControlLeft F1 Digit1 KeyQ . . Fn F2 Digit2 . KeyA KeyZ ",
    "MetaLeft F3 Digit3 KeyW KeyS . . F4 Digit4 KeyE KeyD KeyX AltLeft F5 . KeyR KeyF KeyC . F6 Digit5 ",
    "KeyT KeyG KeyV . F7 Digit6 KeyY . KeyB Space F8 Digit7 KeyU KeyH KeyN . F9 Digit8 . KeyJ KeyM . F10 ",
    "Digit9 KeyI KeyK . . F11 Digit0 KeyO KeyL Comma AltRight F12 Minus KeyP Semicolon Period ",
    "ControlRight PredatorSense . BracketLeft Quote Slash ArrowLeft Insert Equal BracketRight . . . ",
    "Delete . . . ArrowUp ArrowDown Power Backspace Backslash Enter ShiftRight ArrowRight . . . . . . . . ",
    ". . . . . . . . . . . . . . . .",
);

// Sunrex 767B, 767E (UK)
const SUNREX767_UK: &str = concat!(
    "Escape Backquote Tab CapsLock ShiftLeft ControlLeft F1 Digit1 KeyQ . IntlBackslash Fn F2 Digit2 . ",
    "KeyA KeyZ MetaLeft F3 Digit3 KeyW KeyS . . F4 Digit4 KeyE KeyD KeyX AltLeft F5 . KeyR KeyF KeyC . F6 ",
    "Digit5 KeyT KeyG KeyV . F7 Digit6 KeyY . KeyB Space F8 Digit7 KeyU KeyH KeyN . F9 Digit8 . KeyJ KeyM ",
    ". F10 Digit9 KeyI KeyK . . F11 Digit0 KeyO KeyL Comma AltRight F12 Minus KeyP Semicolon Period ",
    "ControlRight PredatorSense . BracketLeft Quote Slash ArrowLeft Insert Equal BracketRight . . . ",
    "Delete . . IntlHash ArrowUp ArrowDown Power Backspace Enter . ShiftRight ArrowRight . . . . . . . . ",
    ". . . . . . . . . . . . . . . .",
);
