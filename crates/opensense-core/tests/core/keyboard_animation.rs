//! C#'s KeyboardAnimationTests: the zoned keyboard's effects as the AN515-57's controller runs them, with values worked
//! out by hand.

use std::collections::BTreeMap;

use opensense_contract::hardware::{KeyboardEffect, KeyboardPayloadLayout, RgbColor};
use opensense_contract::lighting::{LightingDirection, LightingEffect, LightingSettings, ZoneSetting};
use opensense_core::hardware::keyboard_protocol::{self, KeyboardDirection};
use opensense_core::lighting::animation::{KeyboardAnimation, ZONE_COUNT};
use opensense_core::lighting::ec::EcKeyboard;

const PINK: RgbColor = RgbColor::new(255, 45, 85);
const BLACK: RgbColor = RgbColor::BLACK;
const DARK: [RgbColor; 4] = [BLACK; 4];

fn all(color: RgbColor) -> [RgbColor; 4] {
    [color; 4]
}

fn payload(
    effect: KeyboardEffect,
    speed: u8,
    brightness: u8,
    direction: u8,
    color: RgbColor,
    selector: u8,
) -> [u8; 16] {
    let mut payload = [0u8; 16];
    payload[0] = effect as u8;
    payload[1] = speed;
    payload[2] = brightness;
    payload[4] = direction;
    payload[5] = color.r;
    payload[6] = color.g;
    payload[7] = color.b;
    payload[8] = selector;
    payload
}

/// An animation that got `effect` at full brightness, direction 1, in pink, with selector 3 (PredatorSense's layout).
fn start(effect: KeyboardEffect, speed: u8) -> KeyboardAnimation {
    start_with(effect, speed, 100, 1, PINK, 3)
}

fn start_with(
    effect: KeyboardEffect,
    speed: u8,
    brightness: u8,
    direction: u8,
    color: RgbColor,
    selector: u8,
) -> KeyboardAnimation {
    let mut animation = KeyboardAnimation::new();
    animation.receive(&payload(effect, speed, brightness, direction, color, selector));
    animation
}

fn pending(animation: &KeyboardAnimation) -> [RgbColor; 4] {
    std::array::from_fn(|zone| animation.pending(zone))
}

#[test]
fn a_frame_goes_out_after_every_fourth_run() {
    let mut animation = start(KeyboardEffect::Breathing, 1);
    let mut sent = Vec::new();
    let mut previous = *animation.zones();
    for run in 1..=12 {
        animation.advance(1);
        if *animation.zones() != previous {
            sent.push(run);
        }
        previous = *animation.zones();
    }
    assert_eq!(vec![4, 8, 12], sent);
    // Run 12's pulse level: 255 × 12 / 200 = 15, 45 × 12 / 200 = 2, 85 × 12 / 200 = 5.
    assert_eq!(all(RgbColor::new(15, 2, 5)), *animation.zones());
}

#[test]
fn starting_over_sends_black_at_once_but_keeps_the_frame_rhythm() {
    let mut animation = start(KeyboardEffect::Breathing, 50);
    animation.advance(6);
    assert_ne!(DARK, *animation.zones());

    animation.receive(&payload(KeyboardEffect::Neon, 50, 100, 0, BLACK, 3));
    assert_eq!(DARK, *animation.zones());
    // Two runs into the second frame when Neon started: its first frame comes after two more runs, not four.
    animation.advance(1);
    assert_eq!(DARK, *animation.zones());
    animation.advance(1);
    assert_eq!(all(RgbColor::new(127, 0, 0)), *animation.zones());
}

#[test]
fn speed_colour_and_brightness_go_on_without_starting_over_but_a_new_direction_byte_starts_over() {
    let mut animation = start_with(KeyboardEffect::Meteor, 5, 100, 0, PINK, 3);
    animation.advance(40);
    animation.receive(&payload(KeyboardEffect::Meteor, 9, 50, 0, RgbColor::new(0, 255, 0), 3));
    assert_ne!(DARK, *animation.zones());
    animation.advance(1);
    // The level went on climbing from 200, now by 9, in the new colour at half brightness.
    assert_eq!(RgbColor::new(0, 104, 0), animation.pending(0));

    // Meteor ignores the direction, but the controller still starts over when its byte changes.
    animation.receive(&payload(KeyboardEffect::Meteor, 9, 50, 1, RgbColor::new(0, 255, 0), 3));
    assert_eq!(DARK, *animation.zones());
    assert_eq!(DARK, pending(&animation));
}

#[test]
fn breathing_is_full_for_two_runs_at_the_top_and_dark_for_one_between_pulses() {
    let mut animation = start(KeyboardEffect::Breathing, 1);
    let mut level = BTreeMap::new();
    for run in 1..=402 {
        animation.advance(1);
        level.insert(run, animation.pending(0));
    }
    assert_eq!(RgbColor::new(1, 0, 0), level[&1]);
    assert_eq!(PINK, level[&200]);
    assert_eq!(PINK, level[&201]);
    assert_eq!(RgbColor::new(1, 0, 0), level[&400]);
    assert_eq!(BLACK, level[&401]);
    assert_eq!(RgbColor::new(1, 0, 0), level[&402]);
}

#[test]
fn brightness_divides_after_the_pulse_both_truncating() {
    let mut animation = start_with(KeyboardEffect::Breathing, 1, 50, 1, PINK, 3);
    animation.advance(200);
    assert_eq!(RgbColor::new(127, 22, 42), animation.pending(0));
}

#[test]
fn neon_pulses_red_then_green_then_blue() {
    let mut animation = start_with(KeyboardEffect::Neon, 1, 100, 1, BLACK, 3);
    animation.advance(200);
    assert_eq!(all(RgbColor::new(255, 0, 0)), pending(&animation));
    animation.advance(201);
    assert_eq!(DARK, pending(&animation));
    animation.advance(1);
    assert_eq!(all(RgbColor::new(0, 1, 0)), pending(&animation));
    animation.advance(401 + 200);
    assert_eq!(all(RgbColor::new(0, 0, 255)), pending(&animation));
}

fn channels(colors: [RgbColor; 4]) -> Vec<u8> {
    colors.iter().flat_map(|c| [c.r, c.g, c.b]).collect()
}

#[test]
fn wave_starts_each_zone_part_way_through_its_colours() {
    for (direction, expected) in [
        (1, [0, 127, 129, 0, 254, 1, 127, 129, 0, 254, 1, 0]),
        (2, [0, 129, 127, 1, 254, 0, 129, 127, 0, 254, 0, 1]),
    ] {
        let mut animation = start_with(KeyboardEffect::Wave, 1, 100, direction, BLACK, 3);
        animation.advance(1);
        assert_eq!(expected.to_vec(), channels(pending(&animation)), "{direction}");
    }
}

#[test]
fn wave_leaves_a_finished_channel_at_its_last_output() {
    for (direction, expected) in [(1, RgbColor::new(0, 1, 254)), (2, RgbColor::new(0, 254, 2))] {
        let mut animation = start_with(KeyboardEffect::Wave, 1, 100, direction, BLACK, 3);
        animation.advance(127);
        assert_eq!(expected, animation.pending(0), "{direction}");
    }
}

#[test]
fn meteor_runs_to_zone_four_and_back_leaving_faint_tails() {
    let mut animation = start(KeyboardEffect::Meteor, 5);
    let peak = RgbColor::new(250, 44, 83);
    let tail = RgbColor::new(5, 0, 1);
    animation.advance(50);
    assert_eq!([peak, BLACK, BLACK, BLACK], pending(&animation));
    // At the top zone 1 turns to fade and zone 2 starts in the same run.
    animation.advance(1);
    assert_eq!([peak, tail, BLACK, BLACK], pending(&animation));
    // Zone 1 has gone out but keeps its last, faint output.
    animation.advance(50);
    assert_eq!([tail, peak, tail, BLACK], pending(&animation));
    animation.advance(100);
    assert_eq!([tail, tail, tail, peak], pending(&animation));
    // Zone 4 pulses again to turn round; the pulse is back in zone 1 at run 455.
    animation.advance(254);
    assert_eq!([peak, tail, tail, tail], pending(&animation));
}

fn lit(zones: &[usize]) -> [RgbColor; 4] {
    std::array::from_fn(|z| if zones.contains(&z) { PINK } else { BLACK })
}

#[test]
fn shifting_starts_dark_and_fills_from_the_end_the_direction_names() {
    for (direction, first) in [(1, 0), (2, 3)] {
        let mut animation = start_with(KeyboardEffect::Shifting, 1, 100, direction, PINK, 3);
        animation.advance(50);
        assert_eq!(DARK, pending(&animation));
        animation.advance(1);
        assert_eq!(lit(&[first]), pending(&animation), "{direction}");
        animation.advance(51);
        let second = if direction == 1 { 1 } else { 2 };
        assert_eq!(lit(&[first, second]), pending(&animation), "{direction}");
    }
}

#[test]
fn zoom_lights_the_middle_then_all_then_the_middle_then_none() {
    let mut animation = start(KeyboardEffect::Zoom, 1);
    animation.advance(100);
    assert_eq!(DARK, pending(&animation));
    animation.advance(1);
    assert_eq!(lit(&[1, 2]), pending(&animation));
    animation.advance(101);
    assert_eq!(all(PINK), pending(&animation));
    animation.advance(101);
    assert_eq!(lit(&[1, 2]), pending(&animation));
    animation.advance(101);
    assert_eq!(DARK, pending(&animation));
}

#[test]
fn twinkling_blinks_the_whole_keyboard_on_for_half_of_each_blink() {
    // Speed 5: a blink of 150 - 50 = 100 runs; selector 3 lights the first half.
    let mut animation = start(KeyboardEffect::Twinkling, 5);
    animation.advance(50);
    assert_eq!(all(PINK), pending(&animation));
    animation.advance(1);
    assert_eq!(DARK, pending(&animation));
    animation.advance(49);
    assert_eq!(DARK, pending(&animation));
    animation.advance(1);
    assert_eq!(all(PINK), pending(&animation));
}

#[test]
fn twinkling_in_nitrosenses_layout_stays_dark() {
    // NitroSense repeats the record, so byte 8 is the effect (7): no selector, and the on-time is still none.
    let mut animation = start_with(KeyboardEffect::Twinkling, 5, 100, 1, PINK, 7);
    for _ in 0..300 {
        animation.advance(1);
        assert_eq!(DARK, pending(&animation));
    }
}

#[test]
fn twinkling_keeps_its_count_when_it_starts_over() {
    let mut animation = start(KeyboardEffect::Twinkling, 5);
    animation.advance(75);
    animation.receive(&payload(KeyboardEffect::Breathing, 5, 100, 0, PINK, 3));
    animation.receive(&payload(KeyboardEffect::Twinkling, 5, 100, 0, PINK, 3));
    // Run 76 of the blink, past its on-time: the keyboard stays dark until the blink ends.
    animation.advance(1);
    assert_eq!(DARK, pending(&animation));
    animation.advance(24);
    animation.advance(1);
    assert_eq!(all(PINK), pending(&animation));
}

#[test]
fn static_lights_the_zones_that_are_on_at_once() {
    let mut animation = KeyboardAnimation::new();
    animation.set_static_zones(&[
        (true, RgbColor::new(255, 0, 0)),
        (false, RgbColor::new(0, 255, 0)),
        (true, RgbColor::new(0, 0, 255)),
        (true, RgbColor::new(101, 3, 200)),
    ]);
    animation.receive(&keyboard_protocol::backlight_payload(
        KeyboardEffect::Static,
        0,
        50,
        KeyboardDirection::Right,
        BLACK,
        KeyboardPayloadLayout::NitroSense,
    ));
    animation.advance(1);
    assert_eq!(
        [
            RgbColor::new(127, 0, 0),
            BLACK,
            RgbColor::new(0, 0, 127),
            RgbColor::new(50, 1, 100)
        ],
        *animation.zones()
    );
}

#[test]
fn settings_go_to_the_model_as_the_backend_sends_them() {
    let mut animation = KeyboardAnimation::new();
    let twinkling = LightingSettings {
        effect: LightingEffect::Twinkling,
        speed: 5,
        brightness: 100,
        effect_color: "#FF2D55".to_owned(),
        ..Default::default()
    };
    animation.show(&twinkling, 4);
    assert_eq!(Some(KeyboardEffect::Twinkling), animation.effect());
    // PredatorSense's layout carries the selector (3), so it blinks.
    animation.advance(4);
    assert_eq!(all(PINK), *animation.zones());

    let static_zones = LightingSettings {
        effect: LightingEffect::Static,
        brightness: 100,
        zones: vec![
            ZoneSetting::new(true, "#010203"),
            ZoneSetting::new(false, "#FFFFFF"),
            ZoneSetting::new(true, "#FFFFFF"),
        ],
        ..Default::default()
    };
    animation.show(&static_zones, 3);
    animation.advance(1);
    assert_eq!(
        [RgbColor::new(1, 2, 3), BLACK, RgbColor::WHITE, BLACK],
        *animation.zones()
    );
}

#[test]
fn the_backends_payload_clamps_the_speed_and_keeps_the_chosen_colour() {
    for (effect, expected) in [
        (LightingEffect::Static, [0, 0, 75, 0, 0, 0, 0, 0, 0, 1]),
        (LightingEffect::Wave, [3, 9, 75, 0x08, 2, 0, 0, 0, 3, 1]),
        (LightingEffect::Meteor, [6, 9, 75, 0, 0, 0x10, 0x20, 0x30, 3, 1]),
    ] {
        let lighting = LightingSettings {
            effect,
            speed: 12,
            brightness: 75,
            direction: LightingDirection::Left,
            effect_color: "#102030".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            expected,
            EcKeyboard::backlight_payload(&lighting).unwrap()[..10],
            "{effect:?}"
        );
        let ripple = LightingSettings {
            effect: LightingEffect::Ripple,
            ..lighting
        };
        assert_eq!(None, EcKeyboard::backlight_payload(&ripple));
    }
    assert_eq!(4, ZONE_COUNT);
}
