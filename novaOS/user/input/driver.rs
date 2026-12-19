//! One user driver instance per input route. Terminal input and output are unavailable.
#![no_std]
#![no_main]
mod hid;
#[allow(dead_code)]
#[path = "../storage/runtime.rs"]
mod runtime;
mod set2;
#[allow(dead_code)]
#[path = "../../abi/terminal.rs"]
mod tty;
use hid::{Event, Keyboard, Kind, Mouse, Pointer};
use runtime as rt;

// A focused shell may be waiting for a filesystem command. Queue on the same
// private capability, then apply backpressure when its ordinary IPC FIFO is full.
fn session_record(out: u64, kind: u64, packet: &[u8], queued: bool) -> rt::Result<()> {
    if !queued {
        return rt::send(out, kind, packet);
    }
    match rt::send_frame(out, kind, packet, 0, false) {
        Err(rt::WOULD_BLOCK) => loop {
            match rt::send_for(out, kind, packet, rt::TIMEOUT) {
                // The kernel removes the pending offer before returning TIMED_OUT.
                Err(rt::TIMED_OUT) => continue,
                result => return result,
            }
        },
        result => result,
    }
}

fn run_driver() -> rt::Result<()> {
    let (out, raw) = rt::channels()?;
    if rt::call(tty::CONSOLE, tty::INPUT.into(), 0, 0).status != rt::DENIED {
        return Err(rt::DENIED);
    }
    let mut keyboard = None::<Keyboard>;
    let mut mouse = None::<Mouse>;
    let mut set2 = set2::Set2::default();
    let mut generation = 0u32;
    let hz = rt::config(2);
    let queued = rt::config(3) == 0x6f;
    if hz == 0 || hz > 1_000_000 {
        return Err(rt::BAD_ARGUMENT);
    }
    let mut now = 0u64;
    loop {
        let deadline = keyboard.as_ref().and_then(Keyboard::deadline);
        let timeout = deadline.map_or(15000, |t| t.saturating_sub(now).clamp(1, 15000));
        let mut error = Ok(());
        let mut emit = |g: u32, event: Event| {
            if error.is_ok() {
                error = session_record(out, hid::wire::EVENT, &event.encode(g), queued)
            }
        };
        let point = |g: u32, p: Pointer| -> rt::Result<()> {
            session_record(out, hid::wire::POINTER, &p.encode(g), queued)
        };
        let msg = match rt::receive_for(raw, (timeout * hz).div_ceil(1000).clamp(1, 15000)) {
            Ok(m) => m,
            Err(rt::TIMED_OUT) => {
                now = now.saturating_add(timeout);
                if let Some(k) = &mut keyboard {
                    k.tick(now, |e| emit(generation, e))
                }
                error?;
                continue;
            }
            Err(e) => return Err(e),
        };
        now = now.max(msg.tag);
        let b = msg
            .payload
            .get(..msg.len as usize)
            .ok_or(rt::BAD_ARGUMENT)?;
        if msg.kind != 1 || b.is_empty() {
            return Err(rt::BAD_ARGUMENT);
        }
        if b == [4] {
            return session_record(out, hid::wire::END, &[], queued);
        }
        if rt::config(1) == 1 {
            if let [5, byte] = b {
                if let Some(e) = set2.byte(*byte) {
                    emit(1, e)
                }
            } else {
                return Err(rt::BAD_ARGUMENT);
            }
        } else {
            if b.len() < 5 {
                return Err(rt::BAD_ARGUMENT);
            }
            let g = u32::from_le_bytes(b[1..5].try_into().unwrap());
            match b[0] {
                1 if b.len() >= 6 && keyboard.is_none() && mouse.is_none() && g > generation => {
                    match hid::identify(&b[6..], b[5]).map_err(|_| rt::REFUSED)?.0 {
                        Kind::Keyboard => keyboard = Some(Keyboard::default()),
                        Kind::Mouse => mouse = Some(Mouse::default()),
                    }
                    generation = g;
                }
                2 if g == generation && mouse.is_some() => {
                    let m = mouse.as_mut().ok_or(rt::REVOKED)?;
                    let mut sent = Ok(());
                    m.report(&b[5..], |p| sent = point(g, p))
                        .map_err(|_| rt::BAD_ARGUMENT)?;
                    sent?;
                }
                3 if g == generation && b.len() == 5 && mouse.is_some() => {
                    let mut sent = Ok(());
                    mouse.take().ok_or(rt::REVOKED)?.detach(|p| sent = point(g, p));
                    sent?;
                    session_record(out, hid::wire::DETACHED, &g.to_le_bytes(), queued)?;
                    continue;
                }
                2 if g == generation => {
                    let k = keyboard.as_mut().ok_or(rt::REVOKED)?;
                    match k.report(&b[5..], now, |e| emit(g, e)) {
                        Ok(()) => (),
                        Err(hid::Error::Rollover) => continue,
                        Err(_) => return Err(rt::BAD_ARGUMENT),
                    }
                    k.tick(now, |e| emit(g, e));
                }
                3 if g == generation && b.len() == 5 => {
                    keyboard.take().ok_or(rt::REVOKED)?.detach(|e| emit(g, e));
                    error?;
                    session_record(out, hid::wire::DETACHED, &g.to_le_bytes(), queued)?;
                    continue;
                }
                _ => return Err(rt::REVOKED),
            }
        }
        error?;
    }
}
#[unsafe(no_mangle)]
extern "C" fn run() -> ! {
    rt::exit(run_driver().err().unwrap_or(0))
}
