//! Remote control: a viewer's mouse and key messages become input on this PC (Windows, via SendInput in `win.rs`).
//! The same messages as the Python version (`control.py`). They come from the viewer's browser and are untrusted:
//! everything is checked and clamped.
//!   {"t": "m", "x": 0..1, "y": 0..1}                    move (fractions of the shared screen)
//!   {"t": "b", "b": 0|1|2, "d": true|false, "x", "y"}   button left/middle/right down or up, at x, y
//!   {"t": "w", "d": -1200..1200}                        wheel, in Windows units (120 = one notch)
//!   {"t": "k", "c": "KeyA", "d": true|false}            key down/up by its physical position (KeyboardEvent.code)

use std::collections::BTreeSet;

pub const MAX_MESSAGE: usize = 200;

/// One piece of input for SendInput.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// absolute position on the main monitor, 0..=65535 each way
    Move(i32, i32),
    /// MOUSEEVENTF_* button flag
    Button(u32),
    Wheel(i32),
    /// scan code (above 0xFF: an extended key), key up
    Key(u16, bool),
}

/// (down, up) flags for left, middle, right
const BUTTONS: [(u32, u32); 3] = [(0x0002, 0x0004), (0x0020, 0x0040), (0x0008, 0x0010)];

/// KeyboardEvent.code -> keyboard scan code; codes above 0xFF are "extended" keys (0xE0 prefix)
fn scan(code: &str) -> Option<u16> {
    let fixed = match code {
        "Escape" => 0x01,
        "Minus" => 0x0C,
        "Equal" => 0x0D,
        "Backspace" => 0x0E,
        "Tab" => 0x0F,
        "BracketLeft" => 0x1A,
        "BracketRight" => 0x1B,
        "Enter" => 0x1C,
        "ControlLeft" => 0x1D,
        "Semicolon" => 0x27,
        "Quote" => 0x28,
        "Backquote" => 0x29,
        "ShiftLeft" => 0x2A,
        "Backslash" => 0x2B,
        "Comma" => 0x33,
        "Period" => 0x34,
        "Slash" => 0x35,
        "ShiftRight" => 0x36,
        "NumpadMultiply" => 0x37,
        "AltLeft" => 0x38,
        "Space" => 0x39,
        "CapsLock" => 0x3A,
        "NumLock" => 0x45,
        "ScrollLock" => 0x46,
        "Numpad7" => 0x47,
        "Numpad8" => 0x48,
        "Numpad9" => 0x49,
        "NumpadSubtract" => 0x4A,
        "Numpad4" => 0x4B,
        "Numpad5" => 0x4C,
        "Numpad6" => 0x4D,
        "NumpadAdd" => 0x4E,
        "Numpad1" => 0x4F,
        "Numpad2" => 0x50,
        "Numpad3" => 0x51,
        "Numpad0" => 0x52,
        "NumpadDecimal" => 0x53,
        "IntlBackslash" => 0x56,
        "F11" => 0x57,
        "F12" => 0x58,
        "ControlRight" => 0x11D,
        "AltRight" => 0x138,
        "NumpadEnter" => 0x11C,
        "NumpadDivide" => 0x135,
        "Insert" => 0x152,
        "Delete" => 0x153,
        "Home" => 0x147,
        "End" => 0x14F,
        "PageUp" => 0x149,
        "PageDown" => 0x151,
        "ArrowUp" => 0x148,
        "ArrowLeft" => 0x14B,
        "ArrowDown" => 0x150,
        "ArrowRight" => 0x14D,
        "MetaLeft" => 0x15B,
        "MetaRight" => 0x15C,
        "ContextMenu" => 0x15D,
        _ => 0,
    };
    if fixed != 0 {
        return Some(fixed);
    }
    let row = |keys: &str, first: u16, c: char| keys.find(c).map(|i| first + i as u16);
    if let Some(c) = code.strip_prefix("Key").and_then(one_char) {
        return row("QWERTYUIOP", 0x10, c)
            .or_else(|| row("ASDFGHJKL", 0x1E, c))
            .or_else(|| row("ZXCVBNM", 0x2C, c));
    }
    if let Some(c) = code.strip_prefix("Digit").and_then(one_char) {
        return row("1234567890", 0x02, c);
    }
    match code.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()) {
        Some(n @ 1..=10) => Some(0x3A + n),
        _ => None,
    }
}

fn one_char(s: &str) -> Option<char> {
    let mut it = s.chars();
    it.next().filter(|_| it.next().is_none())
}

/// Plays one controller's messages. Remembers what it pressed so `release_all` never leaves a key held down.
#[derive(Default)]
pub struct Injector {
    keys: BTreeSet<u16>,
    buttons: BTreeSet<usize>,
}

impl Injector {
    /// The input one message makes; nothing for anything garbled or hostile.
    pub fn handle(&mut self, raw: &str) -> Vec<Input> {
        if raw.len() > MAX_MESSAGE {
            return vec![];
        }
        let Ok(m) = serde_json::from_str::<serde_json::Value>(raw) else {
            return vec![];
        };
        let frac = |k: &str| m[k].as_f64().filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0));
        let at = || {
            Some(Input::Move(
                (frac("x")? * 65535.0).round() as i32,
                (frac("y")? * 65535.0).round() as i32,
            ))
        };
        let down = m["d"].as_bool();
        match m["t"].as_str() {
            Some("m") => at().into_iter().collect(),
            Some("b") => {
                let (Some(b), Some(down), Some(at)) = (m["b"].as_u64().map(|b| b as usize), down, at()) else {
                    return vec![];
                };
                if b >= BUTTONS.len() || (!down && !self.buttons.contains(&b)) {
                    return vec![];
                }
                if down {
                    self.buttons.insert(b);
                } else {
                    self.buttons.remove(&b);
                }
                vec![at, Input::Button(if down { BUTTONS[b].0 } else { BUTTONS[b].1 })]
            }
            Some("w") => match m["d"].as_i64().map(|d| d.clamp(-1200, 1200) as i32) {
                Some(d) if d != 0 => vec![Input::Wheel(d)],
                _ => vec![],
            },
            Some("k") => {
                let (Some(scan), Some(down)) = (m["c"].as_str().and_then(scan), down) else {
                    return vec![];
                };
                if !down && !self.keys.contains(&scan) {
                    return vec![];
                }
                if down {
                    self.keys.insert(scan);
                } else {
                    self.keys.remove(&scan);
                }
                vec![Input::Key(scan, !down)]
            }
            _ => vec![],
        }
    }

    /// Lets go of every key and button this controller is holding.
    pub fn release_all(&mut self) -> Vec<Input> {
        let keys = std::mem::take(&mut self.keys).into_iter().map(|s| Input::Key(s, true));
        let buttons = std::mem::take(&mut self.buttons)
            .into_iter()
            .map(|b| Input::Button(BUTTONS[b].1));
        keys.chain(buttons).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_become_input_and_bad_ones_nothing() {
        let mut i = Injector::default();
        assert_eq!(
            i.handle(r#"{"t":"m","x":0.5,"y":2}"#),
            [Input::Move(32768, 65535)],
            "clamped to the screen"
        );
        assert_eq!(
            i.handle(r#"{"t":"k","c":"ArrowUp","d":true}"#),
            [Input::Key(0x148, false)]
        );
        assert_eq!(i.handle(r#"{"t":"k","c":"KeyA","d":true}"#), [Input::Key(0x1E, false)]);
        assert_eq!(
            i.handle(r#"{"t":"k","c":"Digit0","d":true}"#),
            [Input::Key(0x0B, false)]
        );
        assert_eq!(i.handle(r#"{"t":"k","c":"F10","d":true}"#), [Input::Key(0x44, false)]);
        assert_eq!(
            i.handle(r#"{"t":"b","b":0,"d":true,"x":0,"y":0}"#),
            [Input::Move(0, 0), Input::Button(0x0002)]
        );
        let long = "x".repeat(500);
        for bad in [
            r#"{"t":"k","c":"Launch","d":true}"#,
            r#"{"t":"k","c":"KeyAA","d":true}"#,
            r#"{"t":"k","c":"F13","d":true}"#,
            r#"{"t":"b","b":7,"d":true,"x":0,"y":0}"#,
            r#"{"t":"m","x":"nan","y":0}"#,
            r#"{"t":"k","c":"KeyB","d":false}"#, // never pressed
            r#"{"t":"b","b":2,"d":false,"x":0,"y":0}"#,
            "[1]",
            "not json",
            &long,
        ] {
            assert!(i.handle(bad).is_empty(), "{bad}");
        }
        assert_eq!(i.handle(r#"{"t":"w","d":99999}"#), [Input::Wheel(1200)]);
        let ups = i.release_all();
        assert_eq!(ups.len(), 5, "{ups:?}");
        assert!(ups.contains(&Input::Key(0x148, true)) && ups.contains(&Input::Button(0x0004)));
        assert!(i.release_all().is_empty(), "nothing is still held");
    }
}
