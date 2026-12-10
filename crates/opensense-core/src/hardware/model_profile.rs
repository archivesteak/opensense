//! Built-in model defaults established from firmware and model configuration. Per-unit keyboard type, zones and timeout
//! functions remain unknown unless established separately; SMBIOS and live interfaces take precedence.

use std::sync::LazyLock;

use opensense_contract::hardware::{KeyboardEffect, KeyboardPayloadLayout};

use super::acer_protocol::names_model;
use super::keyboard_protocol::FIVE_ZONED_EFFECTS;

#[derive(Clone, Debug, PartialEq)]
pub struct AcerModelProfile {
    pub model_code: Option<String>,
    pub operating_modes: Option<bool>,
    pub cpu_fan_count: Option<i32>,
    pub gpu_fan_count: Option<i32>,
    pub system_fan_count: Option<i32>,
    pub rgb_keyboard: Option<bool>,
    pub keyboard_zones: Option<i32>,
    pub keyboard_timeout_hotkey: Option<u8>,
    pub windows_key_lock: Option<bool>,
    pub lcd_overdrive: Option<bool>,
    pub keyboard_layout: Option<KeyboardPayloadLayout>,
    /// The effects the embedded controller's keyboard has, where they are fewer than `ZONED_EFFECTS`.
    pub keyboard_effects: Option<Vec<KeyboardEffect>>,
    pub keyboard_color_scale: Vec<f64>,
}

impl Default for AcerModelProfile {
    fn default() -> Self {
        AcerModelProfile {
            model_code: None,
            operating_modes: None,
            cpu_fan_count: None,
            gpu_fan_count: None,
            system_fan_count: None,
            rgb_keyboard: None,
            keyboard_zones: None,
            keyboard_timeout_hotkey: None,
            windows_key_lock: None,
            lcd_overdrive: None,
            keyboard_layout: None,
            keyboard_effects: None,
            keyboard_color_scale: vec![1.0, 1.0, 1.0],
        }
    }
}

/// The catalog, in the order it is searched.
static MODELS: LazyLock<Vec<(&'static str, AcerModelProfile)>> = LazyLock::new(|| {
    let older = AcerModelProfile {
        operating_modes: Some(false),
        keyboard_layout: Some(KeyboardPayloadLayout::NitroSense),
        ..AcerModelProfile::default()
    };
    let dual_fan = AcerModelProfile {
        cpu_fan_count: Some(1),
        gpu_fan_count: Some(1),
        system_fan_count: Some(0),
        windows_key_lock: Some(true),
        lcd_overdrive: Some(true),
        ..older.clone()
    };
    let modes = AcerModelProfile {
        operating_modes: Some(true),
        ..dual_fan.clone()
    };

    let mut models: Vec<(&'static str, AcerModelProfile)> = Vec::new();
    let mut add = |profile: &AcerModelProfile, codes: &[&'static str]| {
        for code in codes {
            models.push((code, profile.clone()));
        }
    };
    add(&older, &["AN515-42", "AN515-52", "AN515-53"]);
    add(
        &dual_fan,
        &[
            "AN515-43",
            "AN515-44",
            "AN515-45",
            "AN515-51S",
            "AN515-54",
            "AN515-55",
            "AN515-56",
            "AN515-57",
            "AN517-41",
            "AN517-51",
            "AN517-52",
            "AN517-53",
            "AN517-54",
            "AN715-41",
            "AN715-51",
            "AN715-52",
            "N9500-A",
            "T9300",
        ],
    );
    add(
        &modes,
        &[
            "AN515-46", "AN515-47", "AN515-58", "AN517-42", "AN517-43", "AN517-55", "ANX",
        ],
    );
    let mut replace = |code: &str, profile: AcerModelProfile| {
        if let Some(entry) = models.iter_mut().find(|(c, _)| *c == code) {
            entry.1 = profile;
        }
    };
    // This fallback was measured on AN515-57; the caller still verifies the read before enabling it.
    replace(
        "AN515-57",
        AcerModelProfile {
            keyboard_timeout_hotkey: Some(0x84),
            ..dual_fan.clone()
        },
    );
    // Its EC firmware (V1.13) has no handler for effects 6 and 7.
    replace(
        "AN515-45",
        AcerModelProfile {
            keyboard_effects: Some(FIVE_ZONED_EFFECTS.to_vec()),
            ..dual_fan.clone()
        },
    );
    models.push((
        "PTX17-71",
        AcerModelProfile {
            cpu_fan_count: Some(1),
            gpu_fan_count: Some(2),
            system_fan_count: Some(0),
            ..AcerModelProfile::default()
        },
    ));
    models
});

impl AcerModelProfile {
    pub fn for_model(model: Option<&str>) -> AcerModelProfile {
        let Some(model) = model.filter(|m| !m.trim().is_empty()) else {
            return AcerModelProfile::default();
        };
        MODELS
            .iter()
            .find(|(code, _)| names_model(model, code))
            .map(|(code, profile)| AcerModelProfile {
                model_code: Some((*code).to_owned()),
                ..profile.clone()
            })
            .unwrap_or_default()
    }

    pub fn cpu_fan(&self) -> Option<bool> {
        self.cpu_fan_count.map(|c| c > 0)
    }

    pub fn gpu_fan(&self) -> Option<bool> {
        self.gpu_fan_count.map(|c| c > 0)
    }

    pub fn system_fan(&self) -> Option<bool> {
        self.system_fan_count.map(|c| c > 0)
    }
}
