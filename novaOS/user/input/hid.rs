//! USB HID Boot Keyboard and Boot Mouse, HID 1.11 appendix B. Device state belongs to one lease.
#[allow(dead_code)]
#[path = "../../abi/input.rs"]
pub mod wire;
pub use wire::{Edge, Event, Pointer};

#[derive(Debug, Eq, PartialEq)]
pub enum Error {
    Descriptor,
    Ambiguous,
    Report,
    Rollover,
    Detached,
}

/// Boot interface protocols (HID 1.11, 4.3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Keyboard = 1,
    Mouse = 2,
}

/// Walk one complete configuration. Only accept one Boot Keyboard interface with
/// an unambiguous interrupt IN endpoint. The caller must establish Boot Protocol.
pub fn discover(bytes: &[u8], interface: u8) -> Result<u8, Error> {
    walk(bytes, interface, Kind::Keyboard)
}

/// Same rules for one Boot Mouse interface. Its reports carry at least three bytes.
pub fn discover_mouse(bytes: &[u8], interface: u8) -> Result<u8, Error> {
    walk(bytes, interface, Kind::Mouse)
}

/// Select the Boot device kind declared by this interface. Ambiguity is final.
pub fn identify(bytes: &[u8], interface: u8) -> Result<(Kind, u8), Error> {
    match discover(bytes, interface) {
        Ok(ep) => Ok((Kind::Keyboard, ep)),
        Err(Error::Ambiguous) => Err(Error::Ambiguous),
        Err(_) => discover_mouse(bytes, interface).map(|ep| (Kind::Mouse, ep)),
    }
}

fn walk(bytes: &[u8], interface: u8, kind: Kind) -> Result<u8, Error> {
    let min_packet = match kind {
        Kind::Keyboard => 8,
        Kind::Mouse => Mouse::REPORT_MIN as u16,
    };
    if bytes.len() < 9
        || bytes[0..2] != [9, 2]
        || usize::from(u16::from_le_bytes([bytes[2], bytes[3]])) != bytes.len()
    {
        return Err(Error::Descriptor);
    }
    let (mut active, mut seen, mut class, mut endpoint) = (false, false, false, None);
    let mut i = 9;
    while i < bytes.len() {
        let len = usize::from(bytes[i]);
        let d = bytes
            .get(i..i + len)
            .filter(|s| s.len() >= 2)
            .ok_or(Error::Descriptor)?;
        match d[1] {
            4 => {
                if len != 9 {
                    return Err(Error::Descriptor);
                }
                active = d[2] == interface && d[3] == 0;
                if active {
                    if seen {
                        return Err(Error::Ambiguous);
                    }
                    seen = true;
                    if d[4..8] != [1, 3, 1, kind as u8] {
                        return Err(Error::Descriptor);
                    }
                }
            }
            0x21 if active => {
                if class || len != 9 || d[5..7] != [1, 0x22] || d[7..9] == [0, 0] {
                    return Err(Error::Descriptor);
                }
                class = true;
            }
            5 if active => {
                if len != 7 || d[2] & 0x80 == 0 {
                    return Err(Error::Descriptor);
                }
                if d[2] & 0x70 != 0
                    || d[2] & 15 == 0
                    || d[3] != 3
                    || d[6] == 0
                    || (u16::from_le_bytes([d[4], d[5]]) & 0x7ff) < min_packet
                {
                    return Err(Error::Descriptor);
                }
                if endpoint.replace(d[2]).is_some() {
                    return Err(Error::Ambiguous);
                }
            }
            _ => (),
        }
        i += len;
    }
    endpoint.filter(|_| class).ok_or(Error::Descriptor)
}

#[derive(Default)]
pub struct Keyboard {
    mods: u8,
    keys: [u8; 6],
    detached: bool,
    repeat: Option<(u8, u64)>,
}
impl Keyboard {
    pub fn deadline(&self) -> Option<u64> {
        self.repeat.map(|(_, t)| t)
    }
    pub fn tick(&mut self, now: u64, mut emit: impl FnMut(Event)) {
        if let Some((usage, t)) = self.repeat
            && now >= t
        {
            emit(Event {
                usage,
                edge: Edge::Repeat,
                modifiers: self.mods,
            });
            self.repeat = now.checked_add(40).map(|t| (usage, t));
        }
    }
    pub fn report(&mut self, b: &[u8], now: u64, mut emit: impl FnMut(Event)) -> Result<(), Error> {
        if self.detached {
            return Err(Error::Detached);
        }
        let b: &[u8; 8] = b.try_into().map_err(|_| Error::Report)?;
        // Appendix B reserves byte 1. It carries no key or modifier state.
        let keys: &[u8; 6] = b[2..].try_into().unwrap();
        for (i, &k) in keys.iter().enumerate() {
            if (1..=3).contains(&k) {
                self.repeat = None;
                return Err(Error::Rollover);
            }
            if k >= 0xe0 || k != 0 && keys[..i].contains(&k) {
                return Err(Error::Report);
            }
        }
        for &k in &self.keys {
            if k != 0 && !keys.contains(&k) {
                emit(Event {
                    usage: k,
                    edge: Edge::Up,
                    modifiers: self.mods,
                });
                if self.repeat.is_some_and(|(r, _)| r == k) {
                    self.repeat = None
                }
            }
        }
        for i in 0..8 {
            let bit = 1 << i;
            if (self.mods ^ b[0]) & bit != 0 {
                self.mods ^= bit;
                emit(Event {
                    usage: 0xe0 + i,
                    edge: if self.mods & bit != 0 {
                        Edge::Down
                    } else {
                        Edge::Up
                    },
                    modifiers: self.mods,
                });
            }
        }
        for &k in keys {
            if k != 0 && !self.keys.contains(&k) {
                emit(Event {
                    usage: k,
                    edge: Edge::Down,
                    modifiers: self.mods,
                });
                if matches!(k,4..=39|42..=56|79..=82) {
                    self.repeat = now.checked_add(500).map(|t| (k, t))
                }
            }
        }
        self.keys = *keys;
        Ok(())
    }
    pub fn detach(&mut self, emit: impl FnMut(Event)) {
        if !self.detached {
            let _ = self.report(&[0; 8], 0, emit);
            self.detached = true;
            self.repeat = None;
        }
    }
}

/// Boot Mouse state for one lease. Appendix B defines buttons 1 to 3 in byte 0
/// and signed X and Y displacements in bytes 1 and 2. A fourth byte, when the
/// device sends one, is taken as the wheel. Other bytes and bits 3 to 7 of byte 0
/// are device-specific and ignored.
#[derive(Default)]
pub struct Mouse {
    buttons: u8,
    detached: bool,
}
impl Mouse {
    pub const REPORT_MIN: usize = 3;
    pub const REPORT_MAX: usize = 8;

    pub fn buttons(&self) -> u8 {
        self.buttons
    }

    /// Emit at most one event per report: on motion, wheel or a button transition.
    pub fn report(&mut self, b: &[u8], mut emit: impl FnMut(Pointer)) -> Result<(), Error> {
        if self.detached {
            return Err(Error::Detached);
        }
        if !(Self::REPORT_MIN..=Self::REPORT_MAX).contains(&b.len()) {
            return Err(Error::Report);
        }
        let p = Pointer {
            buttons: b[0] & 7,
            dx: i16::from(b[1] as i8),
            dy: i16::from(b[2] as i8),
            wheel: b.get(3).map_or(0, |&w| w as i8),
        };
        if p.buttons != self.buttons || p.dx != 0 || p.dy != 0 || p.wheel != 0 {
            self.buttons = p.buttons;
            emit(p);
        }
        Ok(())
    }

    /// Release every button still held, once, without motion.
    pub fn detach(&mut self, mut emit: impl FnMut(Pointer)) {
        if !self.detached {
            if self.buttons != 0 {
                self.buttons = 0;
                emit(Pointer::default());
            }
            self.detached = true;
        }
    }
}
