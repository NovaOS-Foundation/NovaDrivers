//! Q35 compatibility transport. No interpretation of language or privileged I/O.
use super::hid::{Edge, Event};

#[derive(Default)]
pub struct Set2 {
    extended: bool,
    release: bool,
    pause: u8,
    held: [u64; 4],
    mods: u8,
}
impl Set2 {
    pub fn byte(&mut self, b: u8) -> Option<Event> {
        if self.pause > 0 {
            self.pause -= 1;
            return None;
        }
        match b {
            0xe1 => {
                self.pause = 7;
                self.extended = false;
                self.release = false;
                return None;
            }
            0xe0 => {
                self.extended = true;
                return None;
            }
            0xf0 => {
                self.release = true;
                return None;
            }
            _ => (),
        }
        let extended = core::mem::take(&mut self.extended);
        let release = core::mem::take(&mut self.release);
        let k: u8 = match (extended, b) {
            (true, 0x14) => 0xe4,
            (true, 0x11) => 0xe6,
            (true, 0x1f) => 0xe3,
            (true, 0x27) => 0xe7,
            (true, 0x75) => 82,
            (true, 0x72) => 81,
            (true, 0x6b) => 80,
            (true, 0x74) => 79,
            (true, _) => return None,
            (_, 0x14) => 0xe0,
            (_, 0x12) => 0xe1,
            (_, 0x11) => 0xe2,
            (_, 0x59) => 0xe5,
            (_, 0x1c) => 4,
            (_, 0x32) => 5,
            (_, 0x21) => 6,
            (_, 0x23) => 7,
            (_, 0x24) => 8,
            (_, 0x2b) => 9,
            (_, 0x34) => 10,
            (_, 0x33) => 11,
            (_, 0x43) => 12,
            (_, 0x3b) => 13,
            (_, 0x42) => 14,
            (_, 0x4b) => 15,
            (_, 0x3a) => 16,
            (_, 0x31) => 17,
            (_, 0x44) => 18,
            (_, 0x4d) => 19,
            (_, 0x15) => 20,
            (_, 0x2d) => 21,
            (_, 0x1b) => 22,
            (_, 0x2c) => 23,
            (_, 0x3c) => 24,
            (_, 0x2a) => 25,
            (_, 0x1d) => 26,
            (_, 0x22) => 27,
            (_, 0x35) => 28,
            (_, 0x1a) => 29,
            (_, 0x16) => 30,
            (_, 0x1e) => 31,
            (_, 0x26) => 32,
            (_, 0x25) => 33,
            (_, 0x2e) => 34,
            (_, 0x36) => 35,
            (_, 0x3d) => 36,
            (_, 0x3e) => 37,
            (_, 0x46) => 38,
            (_, 0x45) => 39,
            (_, 0x5a) => 40,
            (_, 0x76) => 41,
            (_, 0x66) => 42,
            (_, 0x0d) => 43,
            (_, 0x29) => 44,
            (_, 0x4e) => 45,
            (_, 0x55) => 46,
            (_, 0x54) => 47,
            (_, 0x5b) => 48,
            (_, 0x5d) => 49,
            (_, 0x4c) => 51,
            (_, 0x52) => 52,
            (_, 0x0e) => 53,
            (_, 0x41) => 54,
            (_, 0x49) => 55,
            (_, 0x4a) => 56,
            (_, 0x58) => 57,
            (_, 0x61) => 100,
            _ => return None,
        };
        let word = &mut self.held[usize::from(k / 64)];
        let bit = 1u64 << (k % 64);
        let was = *word & bit != 0;
        if release && !was {
            return None;
        }
        if release {
            *word &= !bit
        } else {
            *word |= bit
        }
        if k >= 0xe0 {
            if release {
                self.mods &= !(1 << (k - 0xe0))
            } else {
                self.mods |= 1 << (k - 0xe0)
            }
        }
        Some(Event {
            usage: k,
            edge: if release {
                Edge::Up
            } else if was {
                Edge::Repeat
            } else {
                Edge::Down
            },
            modifiers: self.mods,
        })
    }
}
