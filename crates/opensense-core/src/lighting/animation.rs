//! The embedded controller's zoned keyboard lighting, run by run, so a preview moves exactly as the keyboard does
//! (traced from the AN515-57's controller firmware).

use std::time::Duration;

use opensense_contract::hardware::{KeyboardEffect, RgbColor};
use opensense_contract::lighting::LightingSettings;

use super::ec::EcKeyboard;

pub const ZONE_COUNT: usize = 4;

pub const RUNS_PER_FRAME: i32 = 4;

/// How often the controller runs the effect. It is meant to be 10 ms (its backlight timeout counts down in these runs:
/// 3000 of them for 30 s); the exact clock of the controller's timer isn't known.
pub const TICK_LENGTH: Duration = Duration::from_millis(10);

// Breathing and Neon: a phase that climbs by the speed each run; bright at the top, and the run that passes the end is
// dark and starts the next pulse.
const PULSE_TOP: i32 = 200;
const PULSE_END: i32 = 2 * PULSE_TOP + 1;

// Shifting and Zoom: a timer that climbs by a multiple of the speed each run; the run that takes it past this moves the
// pattern one step and starts the timer again.
const STEP_AFTER: i32 = 200;

// Meteor's flags: a zone's bit (zone 1 lowest) while it is lit, and that bit shifted up four while it fades.
const METEOR_FADING: i32 = 4;

// Wave's flags per zone: bits 0-2 while red, green or blue fades, bits 3-5 while it takes part.
const WAVE_ON: i32 = 3;

// Twinkling's on-time for each selector 1-5 (the payload's byte 8): 3/10, 2/5, 1/2, 3/5, 7/10 of the blink.
const TWINKLE_SHARES: [(i32, i32); 5] = [(3, 10), (2, 5), (1, 2), (3, 5), (7, 10)];

// Wave starts every zone part way through its colours, one zone after the other.
const WAVE_START: [[i32; 3]; ZONE_COUNT] = [[0, 128, 128], [0, 255, 0], [128, 128, 0], [255, 0, 0]];
const WAVE_FLAGS_FORWARD: [i32; ZONE_COUNT] = [0x32, 0x32, 0x19, 0x19];
const WAVE_FLAGS_BACKWARD: [i32; ZONE_COUNT] = [0x34, 0x1A, 0x1A, 0x29];

/// The controller runs the effect once per [`TICK_LENGTH`] and sends the four zones to the keyboard after every
/// [`RUNS_PER_FRAME`]th run; [`KeyboardAnimation::zones`] is the last frame sent. All of it is the controller's own
/// integer arithmetic: truncating divisions, 8- and 16-bit wrap-around, and zones that keep the last value written to
/// them when an effect stops updating them. An effect starts over only when the effect byte or the direction byte
/// changes (even for an effect that ignores the direction); speed, colour and brightness are taken up as they come.
/// Starting over sends the zones black at once, but keeps the frame counter and Twinkling's counter and on-time, as the
/// controller does.
#[derive(Clone, Debug)]
pub struct KeyboardAnimation {
    // What the controller was sent: its bytes, as it keeps them. -1 until the first payload.
    effect: i32,
    direction: i32,
    speed: i32,
    brightness: i32,
    twinkle_selector: i32,
    color: RgbColor,
    static_zones: [(bool, RgbColor); ZONE_COUNT],

    // The zones as the effect last wrote them (zone 1 first, R G B), and as the keyboard last got them.
    output: [i32; ZONE_COUNT * 3],
    sent: [RgbColor; ZONE_COUNT],

    // Effect state, set up again when the effect starts over.
    phase: i32,
    neon_channel: usize,
    step_flags: i32,
    mask: i32,
    wave_levels: [i32; ZONE_COUNT * 3],
    wave_flags: [i32; ZONE_COUNT],
    meteor_levels: [i32; ZONE_COUNT],
    meteor_flags: i32,
    meteor_returning: bool,

    // Kept when the effect starts over.
    frame_count: i32,
    twinkle_count: i32,
    twinkle_on: i32,
}

impl Default for KeyboardAnimation {
    fn default() -> Self {
        KeyboardAnimation {
            effect: -1,
            direction: -1,
            speed: 0,
            brightness: 0,
            twinkle_selector: 0,
            color: RgbColor::BLACK,
            static_zones: [(false, RgbColor::BLACK); ZONE_COUNT],
            output: [0; ZONE_COUNT * 3],
            sent: [RgbColor::BLACK; ZONE_COUNT],
            phase: 0,
            neon_channel: 0,
            step_flags: 0,
            mask: 0,
            wave_levels: [0; ZONE_COUNT * 3],
            wave_flags: [0; ZONE_COUNT],
            meteor_levels: [0; ZONE_COUNT],
            meteor_flags: 0,
            meteor_returning: false,
            frame_count: 0,
            twinkle_count: 0,
            twinkle_on: 0,
        }
    }
}

fn byte(value: i32) -> u8 {
    value as u8
}

impl KeyboardAnimation {
    pub fn new() -> Self {
        Self::default()
    }

    /// The four zones as the keyboard last got them (zone 1 first).
    pub fn zones(&self) -> &[RgbColor; ZONE_COUNT] {
        &self.sent
    }

    /// The effect byte last received, or None before any.
    pub fn effect(&self) -> Option<KeyboardEffect> {
        if self.effect < 0 {
            None
        } else {
            KeyboardEffect::from_number(self.effect as i64)
        }
    }

    /// Static's zone switches and colours (`SetGamingLED`, `SetGamingRgbKb`), zone 1 first; zones left out are dark.
    pub fn set_static_zones(&mut self, zones: &[(bool, RgbColor)]) {
        for (z, zone) in self.static_zones.iter_mut().enumerate() {
            *zone = zones.get(z).copied().unwrap_or((false, RgbColor::BLACK));
        }
    }

    /// Takes a `SetGamingKBBacklight` payload (`keyboard_protocol::backlight_payload`): effect, speed, brightness,
    /// direction and colour from the first record, Twinkling's on-time selector from byte 8. Panics on fewer than 8
    /// bytes.
    pub fn receive(&mut self, payload: &[u8]) {
        assert!(payload.len() >= 8, "A backlight payload has at least 8 bytes.");
        self.speed = payload[1] as i32;
        // The controller works in 0..100; Acer's software and OpenSense never send more.
        self.brightness = (payload[2] as i32).min(100);
        self.color = RgbColor::new(payload[5], payload[6], payload[7]);
        self.twinkle_selector = payload.get(8).map_or(0, |b| *b as i32);
        if payload[0] as i32 != self.effect || payload[4] as i32 != self.direction {
            self.effect = payload[0] as i32;
            self.direction = payload[4] as i32;
            self.start_over();
        }
    }

    /// Takes `lighting` as OpenSense sends it to a zoned keyboard (the EC keyboard backend) with `zones` zones. The
    /// colours are as chosen: the per-model correction only evens out the LEDs.
    pub fn show(&mut self, lighting: &LightingSettings, zones: i32) {
        let Some(payload) = EcKeyboard::backlight_payload(lighting) else {
            return;
        };
        let count = zones.clamp(0, ZONE_COUNT as i32) as usize;
        let statics: Vec<(bool, RgbColor)> = (0..count)
            .map(|i| {
                let zone = lighting.zone(i);
                (zone.on, RgbColor::from_hex(Some(&zone.color)))
            })
            .collect();
        self.set_static_zones(&statics);
        self.receive(&payload);
    }

    /// Runs the effect `runs` times.
    pub fn advance(&mut self, runs: i32) {
        for _ in 0..runs {
            self.run();
        }
    }

    /// A zone as the effect last wrote it, which the keyboard gets with the next frame.
    pub fn pending(&self, zone: usize) -> RgbColor {
        RgbColor::new(
            byte(self.output[zone * 3]),
            byte(self.output[zone * 3 + 1]),
            byte(self.output[zone * 3 + 2]),
        )
    }

    fn start_over(&mut self) {
        self.phase = 0;
        self.neon_channel = 0;
        self.step_flags = 1;
        self.mask = 0;
        let flags = if self.direction == 1 {
            WAVE_FLAGS_FORWARD
        } else {
            WAVE_FLAGS_BACKWARD
        };
        for z in 0..ZONE_COUNT {
            self.wave_levels[z * 3..z * 3 + 3].copy_from_slice(&WAVE_START[z]);
            self.wave_flags[z] = flags[z];
        }
        self.meteor_levels = [0; ZONE_COUNT];
        self.meteor_flags = 1;
        self.meteor_returning = false;
        self.output = [0; ZONE_COUNT * 3];
        self.sent = [RgbColor::BLACK; ZONE_COUNT];
    }

    fn run(&mut self) {
        if self.effect < 0 {
            return;
        }
        if self.effect == KeyboardEffect::Static as i32 {
            // Static goes out as soon as it changes, not on the frame rhythm.
            self.run_static();
            self.send();
            return;
        }
        match KeyboardEffect::from_number(self.effect as i64) {
            Some(KeyboardEffect::Breathing) => self.run_breathing(),
            Some(KeyboardEffect::Neon) => self.run_neon(),
            Some(KeyboardEffect::Wave) => self.run_wave(),
            Some(KeyboardEffect::Shifting) => self.run_shifting(),
            Some(KeyboardEffect::Zoom) => self.run_zoom(),
            Some(KeyboardEffect::Meteor) => self.run_meteor(),
            Some(KeyboardEffect::Twinkling) => self.run_twinkling(),
            // An effect the controller doesn't know: the zones stay as they are, the frames still go out.
            _ => {}
        }
        // The counter is tested before it counts: 0, 1, 2, 3, then a frame and 0 again.
        let count = self.frame_count;
        self.frame_count = (count + 1) & 0xFF;
        if count >= RUNS_PER_FRAME - 1 {
            self.frame_count = 0;
            self.send();
        }
    }

    fn send(&mut self) {
        for z in 0..ZONE_COUNT {
            self.sent[z] = self.pending(z);
        }
    }

    fn dim(&self, value: i32) -> i32 {
        value * self.brightness / 100
    }

    fn write(&mut self, zone: usize, color: RgbColor) {
        self.output[zone * 3] = color.r as i32;
        self.output[zone * 3 + 1] = color.g as i32;
        self.output[zone * 3 + 2] = color.b as i32;
    }

    fn fill(&mut self, color: RgbColor) {
        for z in 0..ZONE_COUNT {
            self.write(z, color);
        }
    }

    /// The effect colour times `level`/`full`, then at the brightness.
    fn scaled(&self, level: i32, full: i32) -> RgbColor {
        let c = self.color;
        RgbColor::new(
            byte(self.dim(c.r as i32 * level / full)),
            byte(self.dim(c.g as i32 * level / full)),
            byte(self.dim(c.b as i32 * level / full)),
        )
    }

    fn run_static(&mut self) {
        for z in 0..ZONE_COUNT {
            let (on, c) = self.static_zones[z];
            let color = if on {
                RgbColor::new(
                    byte(self.dim(c.r as i32)),
                    byte(self.dim(c.g as i32)),
                    byte(self.dim(c.b as i32)),
                )
            } else {
                RgbColor::BLACK
            };
            self.write(z, color);
        }
    }

    /// Breathing's and Neon's pulse: 0..200 and back down, or None on the dark run between two pulses.
    fn pulse(&mut self) -> Option<i32> {
        if self.phase < 0xFFFF {
            self.phase = (self.phase + self.speed) & 0xFFFF;
        }
        if self.phase >= PULSE_END {
            self.phase = 0;
            return None;
        }
        Some(if self.phase <= PULSE_TOP {
            self.phase
        } else {
            PULSE_END - self.phase
        })
    }

    fn run_breathing(&mut self) {
        let color = match self.pulse() {
            Some(level) => self.scaled(level, PULSE_TOP),
            None => RgbColor::BLACK,
        };
        self.fill(color);
    }

    /// Red, then green, then blue: each one pulse, the other channels left as they are.
    fn run_neon(&mut self) {
        let Some(level) = self.pulse() else {
            for z in 0..ZONE_COUNT {
                self.output[z * 3 + self.neon_channel] = 0;
            }
            self.neon_channel = (self.neon_channel + 1) % 3;
            return;
        };
        let value = self.dim(255 * level / PULSE_TOP);
        for z in 0..ZONE_COUNT {
            self.output[z * 3 + self.neon_channel] = value;
        }
    }

    /// Each zone's red, green and blue rise and fall in turn, handing over at the top: red to green to blue with
    /// direction 1, red to blue to green otherwise. Zones and channels are done in order, so a channel handed to one not
    /// yet done moves in the same run.
    fn run_wave(&mut self) {
        let forward = self.direction == 1;
        for z in 0..ZONE_COUNT {
            for c in 0..3usize {
                let fading = 1 << c;
                if self.wave_flags[z] & (1 << (c as i32 + WAVE_ON)) == 0 {
                    continue;
                }
                let i = z * 3 + c;
                if self.wave_levels[i] < 255 && self.wave_flags[z] & fading == 0 {
                    if self.wave_levels[i] < 255 - self.speed {
                        self.wave_levels[i] += self.speed;
                        self.output[i] = self.dim(self.wave_levels[i]);
                    } else {
                        // At the top: start fading, bring the next channel in and drop the one before (its output as it
                        // was).
                        self.wave_levels[i] = 255;
                        self.wave_flags[z] |= fading;
                        let next = if forward { (c + 1) % 3 } else { (c + 2) % 3 };
                        let before = if forward { (c + 2) % 3 } else { (c + 1) % 3 };
                        self.wave_levels[z * 3 + before] = 0;
                        self.wave_flags[z] &= !(1 << (before as i32 + WAVE_ON));
                        self.wave_flags[z] |= 1 << (next as i32 + WAVE_ON);
                    }
                }
                if self.wave_flags[z] & fading != 0 {
                    if self.wave_levels[i] > self.speed {
                        self.wave_levels[i] -= self.speed;
                        self.output[i] = self.dim(self.wave_levels[i]);
                    } else {
                        // Out: the channel keeps its last output.
                        self.wave_levels[i] = 0;
                        self.wave_flags[z] &= !fading;
                    }
                }
            }
        }
    }

    /// A pulse of the colour runs from zone 1 to zone 4 and back: each zone rises, and at the top starts fading and
    /// lights the next. The end zones pulse twice, once on the way there and once turning back.
    fn run_meteor(&mut self) {
        for z in 0..ZONE_COUNT {
            let lit = 1 << z;
            let fading = lit << METEOR_FADING;
            if self.meteor_flags & lit == 0 {
                continue;
            }
            if self.meteor_levels[z] < 255 && self.meteor_flags & fading == 0 {
                if self.meteor_levels[z] < 255 - self.speed {
                    self.meteor_levels[z] += self.speed;
                    let color = self.scaled(self.meteor_levels[z], 255);
                    self.write(z, color);
                } else {
                    self.meteor_levels[z] = 255;
                    self.meteor_flags |= fading;
                    let next = z as i32 + if self.meteor_returning { -1 } else { 1 };
                    if (0..ZONE_COUNT as i32).contains(&next) {
                        self.meteor_flags |= 1 << next;
                    }
                }
            }
            if self.meteor_flags & fading != 0 {
                if self.meteor_levels[z] > self.speed {
                    self.meteor_levels[z] -= self.speed;
                    let color = self.scaled(self.meteor_levels[z], 255);
                    self.write(z, color);
                } else {
                    // Out, keeping its last output. An end zone lights again to turn the pulse round.
                    self.meteor_levels[z] = 0;
                    self.meteor_flags &= !(lit | fading);
                    if z == ZONE_COUNT - 1 && !self.meteor_returning {
                        self.meteor_flags |= lit;
                        self.meteor_returning = true;
                    } else if z == 0 && self.meteor_returning {
                        self.meteor_flags |= lit;
                        self.meteor_returning = false;
                    }
                }
            }
        }
    }

    /// The pattern moves one step when the timer, climbing by `rate` times the speed, passes 200.
    fn step_due(&mut self, rate: i32) -> bool {
        self.phase = (self.phase + rate * self.speed) & 0xFFFF;
        if self.phase <= STEP_AFTER {
            return false;
        }
        self.phase = 0;
        true
    }

    /// The zones fill with the colour one by one from one end, then empty one by one from the same end: from zone 1
    /// with direction 1, from zone 4 otherwise. It starts dark.
    fn run_shifting(&mut self) {
        if self.step_due(4) {
            let filling = self.step_flags & 1 != 0;
            self.mask = if self.direction == 1 {
                ((self.mask << 2) | if filling { 0b11 } else { 0 }) & 0xFF
            } else {
                (self.mask >> 2) | if filling { 0b1100_0000 } else { 0 }
            };
            if filling && self.mask == 0xFF {
                self.step_flags = (self.step_flags & !1) | 2;
            } else if self.mask == 0 && self.step_flags & 2 != 0 {
                self.step_flags = (self.step_flags & !2) | 1;
            }
        }
        self.show_mask();
    }

    /// The middle zones, then all four, then the middle ones, then none; it starts dark.
    fn run_zoom(&mut self) {
        if self.step_due(2) {
            (self.step_flags, self.mask) = match self.step_flags {
                1 => (2, 0b0011_1100),
                2 => (4, 0xFF),
                4 => (8, 0b0011_1100),
                8 => (1, 0),
                _ => (self.step_flags, self.mask),
            };
        }
        self.show_mask();
    }

    /// Shifting's and Zoom's zones: two bits each, zone 1 lowest; lit in the colour when either is set.
    fn show_mask(&mut self) {
        let color = self.scaled(1, 1);
        for z in 0..ZONE_COUNT {
            let lit = (self.mask >> (z * 2)) & 0b11 != 0;
            self.write(z, if lit { color } else { RgbColor::BLACK });
        }
    }

    /// The whole keyboard blinks: on for the on-time, then off to the end of the blink. The blink lasts 150 - 10 × speed
    /// runs (16-bit, so speeds over 15 wrap round to long ones); an unknown selector keeps the on-time there was.
    fn run_twinkling(&mut self) {
        self.twinkle_count = (self.twinkle_count + 1) & 0xFFFF;
        let period = (150 - 10 * self.speed) & 0xFFFF;
        self.phase = period;
        if (1..=5).contains(&self.twinkle_selector) {
            let (times, over) = TWINKLE_SHARES[(self.twinkle_selector - 1) as usize];
            self.twinkle_on = ((period * times) & 0xFFFF) / over;
        }
        if self.twinkle_count <= self.twinkle_on {
            let color = self.scaled(1, 1);
            self.fill(color);
        } else {
            self.fill(RgbColor::BLACK);
            if self.twinkle_count >= period {
                self.twinkle_count = 0;
            }
        }
    }
}
