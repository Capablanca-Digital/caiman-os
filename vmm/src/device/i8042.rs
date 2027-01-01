// Keyboard and mouse: the PC's keyboard controller (i8042) with a PS/2
// keyboard on its first port and a PS/2 mouse on its second.
//
// A machine with a screen has them (`--display`), and no other machine:
// what is typed and pointed in the console comes in through here. Every
// system has had a driver for this pair since before it had one for
// anything else, Windows included, so nothing needs installing.
//
//   0x60  data: what a device or the controller has to say (read), a
//         byte for the keyboard or a controller command's argument (write)
//   0x64  status (read), controller command (write)
//   IRQ 1 the keyboard has a byte waiting; IRQ 12 the mouse has
//
// Keys are named as browsers name them (`KeyA`, `Enter`, `ControlLeft`:
// the `code` of a keyboard event), which says where the key is on the
// board and not what letter the guest's layout makes of it.

use std::collections::VecDeque;
use std::sync::Mutex;

pub const DATA_PORT: u16 = 0x60;
pub const COMMAND_PORT: u16 = 0x64;
pub const KEYBOARD_IRQ: u32 = 1;
pub const MOUSE_IRQ: u32 = 12;

// Status register.
const STATUS_OUTPUT_FULL: u8 = 1 << 0;
const STATUS_SYSTEM: u8 = 1 << 2;
const STATUS_COMMAND: u8 = 1 << 3;
const STATUS_UNLOCKED: u8 = 1 << 4;
const STATUS_FROM_MOUSE: u8 = 1 << 5;

// The controller's command byte.
const MODE_KEYBOARD_IRQ: u8 = 1 << 0;
const MODE_MOUSE_IRQ: u8 = 1 << 1;
const MODE_SYSTEM: u8 = 1 << 2;
const MODE_KEYBOARD_OFF: u8 = 1 << 4;
const MODE_MOUSE_OFF: u8 = 1 << 5;
const MODE_TRANSLATE: u8 = 1 << 6;

const ACK: u8 = 0xFA;
const RESEND: u8 = 0xFE;
const SELF_TEST_PASSED: u8 = 0xAA;

/// Bytes a device may have waiting for the guest. A guest that reads
/// nothing loses what does not fit, as with a real keyboard.
const MOST_WAITING: usize = 256;

/// Mouse buttons, as the bits of a PS/2 packet.
pub const BUTTON_LEFT: u8 = 1 << 0;
pub const BUTTON_RIGHT: u8 = 1 << 1;
pub const BUTTON_MIDDLE: u8 = 1 << 2;

/// A key: its name, and its code in scan code sets 1 and 2. A code above
/// 0xFF is one sent after the prefix 0xE0.
struct Key(&'static str, u16, u16);

#[rustfmt::skip]
const KEYS: &[Key] = &[
    Key("Escape", 0x01, 0x76),
    Key("Digit1", 0x02, 0x16), Key("Digit2", 0x03, 0x1E), Key("Digit3", 0x04, 0x26), Key("Digit4", 0x05, 0x25),
    Key("Digit5", 0x06, 0x2E), Key("Digit6", 0x07, 0x36), Key("Digit7", 0x08, 0x3D), Key("Digit8", 0x09, 0x3E),
    Key("Digit9", 0x0A, 0x46), Key("Digit0", 0x0B, 0x45), Key("Minus", 0x0C, 0x4E), Key("Equal", 0x0D, 0x55),
    Key("Backspace", 0x0E, 0x66), Key("Tab", 0x0F, 0x0D),
    Key("KeyQ", 0x10, 0x15), Key("KeyW", 0x11, 0x1D), Key("KeyE", 0x12, 0x24), Key("KeyR", 0x13, 0x2D),
    Key("KeyT", 0x14, 0x2C), Key("KeyY", 0x15, 0x35), Key("KeyU", 0x16, 0x3C), Key("KeyI", 0x17, 0x43),
    Key("KeyO", 0x18, 0x44), Key("KeyP", 0x19, 0x4D), Key("BracketLeft", 0x1A, 0x54), Key("BracketRight", 0x1B, 0x5B),
    Key("Enter", 0x1C, 0x5A), Key("ControlLeft", 0x1D, 0x14),
    Key("KeyA", 0x1E, 0x1C), Key("KeyS", 0x1F, 0x1B), Key("KeyD", 0x20, 0x23), Key("KeyF", 0x21, 0x2B),
    Key("KeyG", 0x22, 0x34), Key("KeyH", 0x23, 0x33), Key("KeyJ", 0x24, 0x3B), Key("KeyK", 0x25, 0x42),
    Key("KeyL", 0x26, 0x4B), Key("Semicolon", 0x27, 0x4C), Key("Quote", 0x28, 0x52), Key("Backquote", 0x29, 0x0E),
    Key("ShiftLeft", 0x2A, 0x12), Key("Backslash", 0x2B, 0x5D),
    Key("KeyZ", 0x2C, 0x1A), Key("KeyX", 0x2D, 0x22), Key("KeyC", 0x2E, 0x21), Key("KeyV", 0x2F, 0x2A),
    Key("KeyB", 0x30, 0x32), Key("KeyN", 0x31, 0x31), Key("KeyM", 0x32, 0x3A), Key("Comma", 0x33, 0x41),
    Key("Period", 0x34, 0x49), Key("Slash", 0x35, 0x4A), Key("ShiftRight", 0x36, 0x59),
    Key("NumpadMultiply", 0x37, 0x7C), Key("AltLeft", 0x38, 0x11), Key("Space", 0x39, 0x29), Key("CapsLock", 0x3A, 0x58),
    Key("F1", 0x3B, 0x05), Key("F2", 0x3C, 0x06), Key("F3", 0x3D, 0x04), Key("F4", 0x3E, 0x0C), Key("F5", 0x3F, 0x03),
    Key("F6", 0x40, 0x0B), Key("F7", 0x41, 0x83), Key("F8", 0x42, 0x0A), Key("F9", 0x43, 0x01), Key("F10", 0x44, 0x09),
    Key("NumLock", 0x45, 0x77), Key("ScrollLock", 0x46, 0x7E),
    Key("Numpad7", 0x47, 0x6C), Key("Numpad8", 0x48, 0x75), Key("Numpad9", 0x49, 0x7D), Key("NumpadSubtract", 0x4A, 0x7B),
    Key("Numpad4", 0x4B, 0x6B), Key("Numpad5", 0x4C, 0x73), Key("Numpad6", 0x4D, 0x74), Key("NumpadAdd", 0x4E, 0x79),
    Key("Numpad1", 0x4F, 0x69), Key("Numpad2", 0x50, 0x72), Key("Numpad3", 0x51, 0x7A), Key("Numpad0", 0x52, 0x70),
    Key("NumpadDecimal", 0x53, 0x71), Key("IntlBackslash", 0x56, 0x61), Key("F11", 0x57, 0x78), Key("F12", 0x58, 0x07),
    Key("NumpadEnter", 0x11C, 0x15A), Key("ControlRight", 0x11D, 0x114), Key("NumpadDivide", 0x135, 0x14A),
    Key("PrintScreen", 0x137, 0x17C), Key("AltRight", 0x138, 0x111),
    Key("Home", 0x147, 0x16C), Key("ArrowUp", 0x148, 0x175), Key("PageUp", 0x149, 0x17D),
    Key("ArrowLeft", 0x14B, 0x16B), Key("ArrowRight", 0x14D, 0x174),
    Key("End", 0x14F, 0x169), Key("ArrowDown", 0x150, 0x172), Key("PageDown", 0x151, 0x17A),
    Key("Insert", 0x152, 0x170), Key("Delete", 0x153, 0x171),
    Key("MetaLeft", 0x15B, 0x11F), Key("MetaRight", 0x15C, 0x127), Key("ContextMenu", 0x15D, 0x12F),
];

/// Whether there is a key of that name.
pub fn knows_key(name: &str) -> bool {
    KEYS.iter().any(|k| k.0 == name)
}

/// What a device has waiting: bytes of its own (answers to commands),
/// which the controller may have to translate, and keys, whose bytes
/// depend on how the guest wants them when it comes to read them.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Said {
    Byte(u8),
    Key { key: usize, down: bool },
}

struct Keyboard {
    waiting: VecDeque<Said>,
    /// Sends keys (the guest may tell it to hold its tongue).
    scanning: bool,
    /// The scan code set the guest chose: 2 unless it says otherwise.
    set: u8,
    /// The command whose argument the next byte is.
    expecting: Option<u8>,
}

struct Mouse {
    waiting: VecDeque<u8>,
    reporting: bool,
    rate: u8,
    resolution: u8,
    /// The last three sample rates set: 200, 100, 80 in a row is how a
    /// driver asks for the wheel.
    rates: [u8; 3],
    wheel: bool,
    buttons: u8,
    expecting: Option<u8>,
}

struct Inner {
    mode: u8,
    status: u8,
    /// The byte in the output buffer, with whether the mouse said it.
    output: Option<(u8, bool)>,
    /// What the controller itself has to answer: before anything a device says.
    answers: VecDeque<u8>,
    /// The controller command whose argument the next data byte is.
    expecting: Option<u8>,
    keyboard: Keyboard,
    mouse: Mouse,
}

pub struct I8042 {
    inner: Mutex<Inner>,
    /// Raises and lowers an interrupt line.
    line: Box<dyn Fn(u32, bool) + Send + Sync>,
}

impl I8042 {
    pub fn new(line: Box<dyn Fn(u32, bool) + Send + Sync>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                // As a PC's firmware leaves it: both devices heard, with
                // interrupts, and the keyboard's codes translated to set 1.
                mode: MODE_KEYBOARD_IRQ | MODE_MOUSE_IRQ | MODE_SYSTEM | MODE_TRANSLATE,
                status: STATUS_SYSTEM | STATUS_UNLOCKED,
                output: None,
                answers: VecDeque::new(),
                expecting: None,
                keyboard: Keyboard { waiting: VecDeque::new(), scanning: true, set: 2, expecting: None },
                mouse: Mouse { waiting: VecDeque::new(), reporting: false, rate: 100, resolution: 2, rates: [0; 3], wheel: false, buttons: 0, expecting: None },
            }),
            line,
        }
    }

    /// What the controller, the keyboard and the mouse hold, for saving a
    /// machine. A key still waiting is saved by its name.
    pub fn saved(&self) -> serde_json::Value {
        use serde_json::json;
        let inner = self.inner.lock().unwrap();
        let (k, m) = (&inner.keyboard, &inner.mouse);
        let waiting: Vec<serde_json::Value> = k.waiting.iter().map(|said| match said {
            Said::Byte(byte) => json!(byte),
            Said::Key { key, down } => json!([KEYS[*key].0, down]),
        }).collect();
        json!({
            "mode": inner.mode, "status": inner.status,
            "output": inner.output.map(|(byte, mouse)| json!([byte, mouse])),
            "answers": inner.answers.iter().collect::<Vec<_>>(),
            "expecting": inner.expecting,
            "keyboard": { "waiting": waiting, "scanning": k.scanning, "set": k.set, "expecting": k.expecting },
            "mouse": {
                "waiting": m.waiting.iter().collect::<Vec<_>>(), "reporting": m.reporting, "rate": m.rate,
                "resolution": m.resolution, "rates": m.rates, "wheel": m.wheel, "buttons": m.buttons, "expecting": m.expecting,
            },
        })
    }

    /// Put back what `saved` gave. The interrupt lines are not touched:
    /// they come back with the machine's interrupt controllers.
    pub fn restore(&self, saved: &serde_json::Value) -> anyhow::Result<()> {
        anyhow::ensure!(saved.is_object(), "the saved machine has no keyboard and mouse, and this one has them");
        let byte = |v: &serde_json::Value| v.as_u64().map(|n| n as u8);
        let bytes = |v: &serde_json::Value| v.as_array().into_iter().flatten().filter_map(byte).collect::<VecDeque<u8>>();
        let need = |v: &serde_json::Value, what: &str| byte(v).ok_or_else(|| anyhow::anyhow!("the saved keyboard and mouse lack {what}"));
        let (k, m) = (&saved["keyboard"], &saved["mouse"]);
        let mut inner = self.inner.lock().unwrap();
        inner.mode = need(&saved["mode"], "the controller's mode")?;
        inner.status = need(&saved["status"], "the controller's status")?;
        inner.output = saved["output"].as_array().and_then(|o| Some((byte(o.first()?)?, o.get(1)?.as_bool()?)));
        inner.answers = bytes(&saved["answers"]);
        inner.expecting = byte(&saved["expecting"]);
        inner.keyboard.waiting = k["waiting"].as_array().into_iter().flatten().filter_map(|said| match said.as_array() {
            None => byte(said).map(Said::Byte),
            Some(key) => Some(Said::Key { key: KEYS.iter().position(|known| Some(known.0) == key.first().and_then(|n| n.as_str()))?, down: key.get(1)?.as_bool()? }),
        }).collect();
        inner.keyboard.scanning = k["scanning"].as_bool().unwrap_or(true);
        inner.keyboard.set = need(&k["set"], "the keyboard's scan code set")?;
        inner.keyboard.expecting = byte(&k["expecting"]);
        inner.mouse.waiting = bytes(&m["waiting"]);
        inner.mouse.reporting = m["reporting"].as_bool().unwrap_or(false);
        inner.mouse.rate = need(&m["rate"], "the mouse's rate")?;
        inner.mouse.resolution = need(&m["resolution"], "the mouse's resolution")?;
        for (rate, saved) in inner.mouse.rates.iter_mut().zip(m["rates"].as_array().into_iter().flatten()) {
            *rate = byte(saved).unwrap_or(0);
        }
        inner.mouse.wheel = m["wheel"].as_bool().unwrap_or(false);
        inner.mouse.buttons = byte(&m["buttons"]).unwrap_or(0);
        inner.mouse.expecting = byte(&m["expecting"]);
        Ok(())
    }

    /// A key goes down or comes up. False if there is no key of that name.
    pub fn key(&self, name: &str, down: bool) -> bool {
        let Some(key) = KEYS.iter().position(|k| k.0 == name) else { return false };
        let mut inner = self.inner.lock().unwrap();
        if inner.keyboard.scanning && inner.keyboard.waiting.len() < MOST_WAITING {
            inner.keyboard.waiting.push_back(Said::Key { key, down });
        }
        self.fill(&mut inner);
        true
    }

    /// The mouse moved by so much (right and down are positive, as on a
    /// screen), its wheel turned (down is positive) and, when given, these
    /// are the buttons held from now on.
    pub fn mouse(&self, dx: i32, dy: i32, wheel: i32, buttons: Option<u8>) {
        let mut inner = self.inner.lock().unwrap();
        let mouse = &mut inner.mouse;
        if let Some(buttons) = buttons {
            mouse.buttons = buttons & (BUTTON_LEFT | BUTTON_RIGHT | BUTTON_MIDDLE);
        }
        if mouse.reporting {
            // A packet carries nine bits each way: a long move is several.
            let (mut dx, mut dy, mut wheel) = (dx, -dy, wheel);
            loop {
                let (x, y, z) = (dx.clamp(-255, 255), dy.clamp(-255, 255), wheel.clamp(-8, 7));
                let packet = mouse.packet(x, y, z);
                if mouse.waiting.len() + packet.len() > MOST_WAITING {
                    break;
                }
                mouse.waiting.extend(packet);
                (dx, dy, wheel) = (dx - x, dy - y, wheel - z);
                if (dx, dy, wheel) == (0, 0, 0) {
                    break;
                }
            }
        }
        self.fill(&mut inner);
    }

    /// Returns false if the port is not the controller's.
    pub fn io_read(&self, port: u16, data: &mut [u8]) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let value = match port {
            DATA_PORT => {
                let (value, from_mouse) = inner.output.take().unwrap_or((0, false));
                inner.status &= !(STATUS_OUTPUT_FULL | STATUS_FROM_MOUSE);
                (self.line)(if from_mouse { MOUSE_IRQ } else { KEYBOARD_IRQ }, false);
                self.fill(&mut inner);
                value
            }
            COMMAND_PORT => inner.status,
            _ => return false,
        };
        data.fill(0xFF);
        if let Some(first) = data.first_mut() {
            *first = value;
        }
        true
    }

    /// Returns false if the port is not the controller's.
    pub fn io_write(&self, port: u16, data: &[u8]) -> bool {
        let Some(&value) = data.first() else { return false };
        let mut inner = self.inner.lock().unwrap();
        match port {
            COMMAND_PORT => {
                inner.status |= STATUS_COMMAND;
                inner.command(value);
            }
            DATA_PORT => {
                inner.status &= !STATUS_COMMAND;
                inner.data(value);
            }
            _ => return false,
        }
        self.fill(&mut inner);
        true
    }

    /// Put the next byte anyone has to say in the output buffer, if it is
    /// empty, and tell the guest with the interrupt of whoever said it.
    fn fill(&self, inner: &mut Inner) {
        if inner.output.is_some() {
            return;
        }
        let translate = inner.mode & MODE_TRANSLATE != 0;
        let (value, from_mouse) = if let Some(value) = inner.answers.pop_front() {
            (value, false)
        } else if inner.mode & MODE_KEYBOARD_OFF == 0 && !inner.keyboard.waiting.is_empty() {
            (inner.keyboard.next(translate), false)
        } else if inner.mode & MODE_MOUSE_OFF == 0 && !inner.mouse.waiting.is_empty() {
            (inner.mouse.waiting.pop_front().unwrap(), true)
        } else {
            return;
        };
        inner.output = Some((value, from_mouse));
        inner.status |= STATUS_OUTPUT_FULL | if from_mouse { STATUS_FROM_MOUSE } else { 0 };
        if from_mouse && inner.mode & MODE_MOUSE_IRQ != 0 {
            (self.line)(MOUSE_IRQ, true);
        } else if !from_mouse && inner.mode & MODE_KEYBOARD_IRQ != 0 {
            (self.line)(KEYBOARD_IRQ, true);
        }
    }
}

impl Inner {
    /// A controller command.
    fn command(&mut self, command: u8) {
        self.expecting = None;
        match command {
            0x20 => self.answers.push_back(self.mode),
            0x60 | 0xD1 | 0xD2 | 0xD3 | 0xD4 => self.expecting = Some(command),
            0xA7 => self.mode |= MODE_MOUSE_OFF,
            0xA8 => self.mode &= !MODE_MOUSE_OFF,
            0xA9 | 0xAB => self.answers.push_back(0x00), // the port's lines are in order
            0xAA => {
                self.status |= STATUS_SYSTEM;
                self.answers.push_back(0x55);
            }
            0xAD => self.mode |= MODE_KEYBOARD_OFF,
            0xAE => self.mode &= !MODE_KEYBOARD_OFF,
            0xC0 => self.answers.push_back(0x00),
            // Output port: the reset line not pulled, A20 open.
            0xD0 => self.answers.push_back(0x03),
            // The rest set lines this machine does not have (0xFE, the
            // reset line, is taken by the platform before it gets here).
            _ => {}
        }
    }

    /// A byte on the data port: the argument of a controller command, or
    /// something for the keyboard.
    fn data(&mut self, value: u8) {
        match self.expecting.take() {
            Some(0x60) => self.mode = value,
            Some(0xD1) => {} // the output port's lines: none here
            // "As if a device had said it": drivers test a port with this.
            Some(0xD2) => self.keyboard.waiting.push_back(Said::Byte(value)),
            Some(0xD3) => self.mouse.waiting.push_back(value),
            Some(0xD4) => self.mouse.told(value),
            _ => {
                // Talking to the keyboard turns it on again.
                self.mode &= !MODE_KEYBOARD_OFF;
                self.keyboard.told(value);
            }
        }
    }
}

impl Keyboard {
    fn say(&mut self, bytes: &[u8]) {
        self.waiting.extend(bytes.iter().map(|&b| Said::Byte(b)));
    }

    /// A byte from the guest to the keyboard.
    fn told(&mut self, value: u8) {
        if let Some(command) = self.expecting.take() {
            match command {
                // Which scan code set: 0 asks, anything else chooses.
                0xF0 if value == 0 => {
                    let set = self.set;
                    self.say(&[ACK, set]);
                }
                0xF0 if (1..=2).contains(&value) => {
                    self.set = value;
                    self.say(&[ACK]);
                }
                0xF0 => self.say(&[RESEND]),
                _ => self.say(&[ACK]), // lights, repeat rate: nothing to do
            }
            return;
        }
        match value {
            0xED | 0xF0 | 0xF3 => {
                self.expecting = Some(value);
                self.say(&[ACK]);
            }
            0xEE => self.say(&[0xEE]),
            0xF2 => self.say(&[ACK, 0xAB, 0x83]),
            0xF4 => {
                self.scanning = true;
                self.say(&[ACK]);
            }
            0xF5 => {
                self.scanning = false;
                self.say(&[ACK]);
            }
            0xF6 => {
                (self.scanning, self.set) = (true, 2);
                self.say(&[ACK]);
            }
            0xFF => {
                self.waiting.clear();
                (self.scanning, self.set) = (true, 2);
                self.say(&[ACK, SELF_TEST_PASSED]);
            }
            0xF7..=0xFD => self.say(&[ACK]),
            _ => self.say(&[RESEND]),
        }
    }

    /// The next byte for the guest. A key is spelt out when its turn
    /// comes: its first byte is returned and the rest go to the front.
    fn next(&mut self, translate: bool) -> u8 {
        match self.waiting.pop_front() {
            None => 0,
            // What the controller's translation makes of the bytes a
            // keyboard answers with (the keys it translates itself).
            Some(Said::Byte(byte)) if translate => match byte {
                0x83 => 0x41,
                0x01 => 0x43,
                0x02 => 0x41,
                other => other,
            },
            Some(Said::Byte(byte)) => byte,
            Some(Said::Key { key, down }) => {
                let Key(_, one, two) = KEYS[key];
                let mut bytes = Vec::with_capacity(3);
                // Set 1, chosen or made by translation: a key coming up
                // is its code with the top bit set. Set 2: the code after 0xF0.
                let code = if translate || self.set == 1 { one } else { two };
                if code > 0xFF {
                    bytes.push(0xE0);
                }
                let code = code as u8;
                match (translate || self.set == 1, down) {
                    (_, true) => bytes.push(code),
                    (true, false) => bytes.push(code | 0x80),
                    (false, false) => bytes.extend([0xF0, code]),
                }
                for &byte in bytes[1..].iter().rev() {
                    self.waiting.push_front(Said::Byte(byte));
                }
                // The rest are already as the guest wants them: marked so
                // by going through `Byte`, which leaves them alone (none
                // of 0x01, 0x02 or 0x83 can follow a first byte: see the
                // test `no_key_is_spoilt_by_translation`).
                bytes[0]
            }
        }
    }
}

impl Mouse {
    fn packet(&self, dx: i32, dy: i32, wheel: i32) -> Vec<u8> {
        let first = 0x08 | self.buttons | if dx < 0 { 0x10 } else { 0 } | if dy < 0 { 0x20 } else { 0 };
        let mut packet = vec![first, dx as u8, dy as u8];
        if self.wheel {
            packet.push(wheel as i8 as u8);
        }
        packet
    }

    fn defaults(&mut self) {
        (self.reporting, self.rate, self.resolution) = (false, 100, 2);
    }

    /// A byte from the guest to the mouse.
    fn told(&mut self, value: u8) {
        if let Some(command) = self.expecting.take() {
            match command {
                0xF3 => {
                    self.rate = value;
                    self.rates = [self.rates[1], self.rates[2], value];
                    if self.rates == [200, 100, 80] {
                        self.wheel = true;
                    }
                }
                0xE8 => self.resolution = value,
                _ => {}
            }
            self.waiting.push_back(ACK);
            return;
        }
        match value {
            0xE8 | 0xF3 => {
                self.expecting = Some(value);
                self.waiting.push_back(ACK);
            }
            // Status: mode and buttons, resolution, rate.
            0xE9 => {
                let held = |button: u8, bit: u8| if self.buttons & button != 0 { bit } else { 0 };
                let status = if self.reporting { 0x20 } else { 0 } | held(BUTTON_LEFT, 0x04) | held(BUTTON_MIDDLE, 0x02) | held(BUTTON_RIGHT, 0x01);
                self.waiting.extend([ACK, status, self.resolution, self.rate]);
            }
            0xEB => {
                self.waiting.push_back(ACK);
                let packet = self.packet(0, 0, 0);
                self.waiting.extend(packet);
            }
            0xF2 => self.waiting.extend([ACK, if self.wheel { 0x03 } else { 0x00 }]),
            0xF4 => {
                self.reporting = true;
                self.waiting.push_back(ACK);
            }
            0xF5 => {
                self.reporting = false;
                self.waiting.push_back(ACK);
            }
            0xF6 => {
                self.defaults();
                self.waiting.push_back(ACK);
            }
            0xFF => {
                self.waiting.clear();
                self.defaults();
                self.wheel = false;
                self.rates = [0; 3];
                self.waiting.extend([ACK, SELF_TEST_PASSED, 0x00]);
            }
            0xE6 | 0xE7 | 0xEA | 0xEC | 0xEE | 0xF0 => self.waiting.push_back(ACK),
            _ => self.waiting.push_back(RESEND),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A controller, and the lines it raised or lowered, in order.
    fn controller() -> (I8042, Arc<Mutex<Vec<(u32, bool)>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&lines);
        (I8042::new(Box::new(move |irq, level| seen.lock().unwrap().push((irq, level)))), lines)
    }

    fn status(c: &I8042) -> u8 {
        let mut b = [0u8];
        assert!(c.io_read(COMMAND_PORT, &mut b));
        b[0]
    }

    /// Everything waiting, as a guest reads it: while the status says so.
    fn read_all(c: &I8042) -> Vec<u8> {
        let mut all = Vec::new();
        while status(c) & STATUS_OUTPUT_FULL != 0 {
            let mut b = [0u8];
            c.io_read(DATA_PORT, &mut b);
            all.push(b[0]);
        }
        all
    }

    fn command(c: &I8042, value: u8) {
        assert!(c.io_write(COMMAND_PORT, &[value]));
    }

    fn data(c: &I8042, value: u8) {
        assert!(c.io_write(DATA_PORT, &[value]));
    }

    fn to_mouse(c: &I8042, value: u8) {
        command(c, 0xD4);
        data(c, value);
    }

    #[test]
    fn the_controller_answers_what_drivers_ask_first() {
        let (c, _) = controller();
        assert_eq!(status(&c) & STATUS_OUTPUT_FULL, 0);
        command(&c, 0xAA);
        assert_eq!(read_all(&c), [0x55]);
        command(&c, 0xAB);
        assert_eq!(read_all(&c), [0x00]);
        command(&c, 0xA9);
        assert_eq!(read_all(&c), [0x00]);
        // The command byte reads back as written.
        command(&c, 0x60);
        data(&c, 0x47);
        command(&c, 0x20);
        assert_eq!(read_all(&c), [0x47]);
        // The loop test of the second port: what is written comes back, marked as the mouse's.
        command(&c, 0xD3);
        data(&c, 0x5A);
        assert_eq!(status(&c) & (STATUS_OUTPUT_FULL | STATUS_FROM_MOUSE), STATUS_OUTPUT_FULL | STATUS_FROM_MOUSE);
        assert_eq!(read_all(&c), [0x5A]);
        // Other ports are not its own.
        assert!(!c.io_read(0x61, &mut [0u8]));
        assert!(!c.io_write(0x61, &[0]));
    }

    #[test]
    fn the_keyboard_answers_and_sends_keys_translated() {
        let (c, lines) = controller();
        data(&c, 0xFF);
        assert_eq!(read_all(&c), [ACK, SELF_TEST_PASSED]);
        data(&c, 0xF2);
        assert_eq!(read_all(&c), [ACK, 0xAB, 0x41]);
        data(&c, 0xED);
        data(&c, 0x02);
        assert_eq!(read_all(&c), [ACK, ACK]);
        lines.lock().unwrap().clear();

        assert!(c.key("KeyA", true));
        assert!(c.key("KeyA", false));
        assert!(c.key("Delete", true));
        assert!(c.key("Delete", false));
        assert!(!c.key("NoSuchKey", true));
        // One byte at a time: the line is up for the first only.
        assert_eq!(*lines.lock().unwrap(), [(KEYBOARD_IRQ, true)]);
        assert_eq!(read_all(&c), [0x1E, 0x9E, 0xE0, 0x53, 0xE0, 0xD3]);
        // Each byte read lowers the line, and the next one raises it again.
        let lines = lines.lock().unwrap();
        assert_eq!(lines.iter().filter(|l| **l == (KEYBOARD_IRQ, true)).count(), 6);
        assert_eq!(lines.last(), Some(&(KEYBOARD_IRQ, false)));
    }

    #[test]
    fn untranslated_the_keys_come_in_set_2() {
        let (c, _) = controller();
        command(&c, 0x60);
        data(&c, MODE_KEYBOARD_IRQ | MODE_SYSTEM);
        c.key("KeyA", true);
        c.key("KeyA", false);
        c.key("ArrowUp", true);
        c.key("ArrowUp", false);
        assert_eq!(read_all(&c), [0x1C, 0xF0, 0x1C, 0xE0, 0x75, 0xE0, 0xF0, 0x75]);
        data(&c, 0xF2);
        assert_eq!(read_all(&c), [ACK, 0xAB, 0x83]);
        data(&c, 0xF0);
        data(&c, 0x00);
        assert_eq!(read_all(&c), [ACK, ACK, 0x02]);
    }

    #[test]
    fn no_key_is_spoilt_by_translation() {
        // A key's bytes after the first go back to the queue as plain
        // bytes, and plain bytes are translated when the controller
        // translates: none of them may be one that translation changes.
        for Key(name, one, _) in KEYS {
            let code = *one as u8;
            for byte in [code, code | 0x80] {
                assert!(![0x01, 0x02, 0x83].contains(&byte) || *one <= 0xFF, "{name}");
            }
        }
        // And the names are all different.
        for (n, key) in KEYS.iter().enumerate() {
            assert!(KEYS[n + 1..].iter().all(|other| other.0 != key.0 && other.1 != key.1 && other.2 != key.2), "{}", key.0);
        }
        assert!(knows_key("ControlLeft") && !knows_key("controlleft"));
    }

    #[test]
    fn a_keyboard_turned_off_keeps_its_keys_for_later() {
        let (c, _) = controller();
        command(&c, 0xAD);
        c.key("Enter", true);
        assert!(read_all(&c).is_empty());
        command(&c, 0xAE);
        assert_eq!(read_all(&c), [0x1C]);
        // One told to stop scanning drops them.
        data(&c, 0xF5);
        assert_eq!(read_all(&c), [ACK]);
        c.key("Enter", true);
        assert!(read_all(&c).is_empty());
    }

    #[test]
    fn the_mouse_reports_once_asked_to() {
        let (c, lines) = controller();
        to_mouse(&c, 0xFF);
        assert_eq!(read_all(&c), [ACK, SELF_TEST_PASSED, 0x00]);
        to_mouse(&c, 0xF2);
        assert_eq!(read_all(&c), [ACK, 0x00]);
        // Not yet asked to report: a move is not told.
        c.mouse(5, 5, 0, Some(0));
        assert!(read_all(&c).is_empty());
        to_mouse(&c, 0xF4);
        assert_eq!(read_all(&c), [ACK]);
        lines.lock().unwrap().clear();

        // Right and down on the screen: x positive, y negative.
        c.mouse(10, 3, 0, Some(BUTTON_LEFT));
        assert_eq!(lines.lock().unwrap().first(), Some(&(MOUSE_IRQ, true)));
        assert_eq!(status(&c) & STATUS_FROM_MOUSE, STATUS_FROM_MOUSE);
        assert_eq!(read_all(&c), [0x08 | 0x20 | BUTTON_LEFT, 10, 0xFD]);
        // A move that says nothing of the buttons leaves them held.
        c.mouse(1, 0, 0, None);
        assert_eq!(read_all(&c), [0x08 | BUTTON_LEFT, 1, 0]);
        // A long move is several packets that add up to it.
        c.mouse(-600, 0, 0, Some(0));
        assert_eq!(read_all(&c), [0x18, 0x01, 0, 0x18, 0x01, 0, 0x18, 0xA6, 0]);
    }

    #[test]
    fn the_mouse_has_a_wheel_for_who_knows_to_ask() {
        let (c, _) = controller();
        for rate in [200, 100, 80] {
            to_mouse(&c, 0xF3);
            to_mouse(&c, rate);
        }
        to_mouse(&c, 0xF2);
        to_mouse(&c, 0xF4);
        assert_eq!(read_all(&c), [ACK, ACK, ACK, ACK, ACK, ACK, ACK, 0x03, ACK]);
        c.mouse(0, 0, 1, Some(0));
        c.mouse(0, 0, -1, Some(BUTTON_RIGHT));
        assert_eq!(read_all(&c), [0x08, 0, 0, 0x01, 0x08 | BUTTON_RIGHT, 0, 0, 0xFF]);
        // Status: reporting, right button held; resolution; rate.
        to_mouse(&c, 0xE9);
        assert_eq!(read_all(&c), [ACK, 0x20 | 0x01, 2, 80]);
    }

    #[test]
    fn the_keyboard_goes_before_the_mouse_and_answers_before_both() {
        let (c, _) = controller();
        to_mouse(&c, 0xF4);
        read_all(&c);
        c.mouse(1, 0, 0, Some(0));
        c.key("Space", true);
        command(&c, 0x20);
        // The first mouse byte was already in the buffer.
        let all = read_all(&c);
        assert_eq!(all[0], 0x08);
        assert_eq!(&all[1..3], [0x47, 0x39]);
        assert_eq!(&all[3..], [1, 0]);
    }

    #[test]
    fn a_saved_keyboard_and_mouse_go_on_where_they_were() {
        let (c, _) = controller();
        // The guest asks for the wheel and for reports, and a key and a
        // movement are waiting when the machine is saved.
        for rate in [200u8, 100, 80] {
            c.io_write(COMMAND_PORT, &[0xD4]); c.io_write(DATA_PORT, &[0xF3]);
            c.io_write(COMMAND_PORT, &[0xD4]); c.io_write(DATA_PORT, &[rate]);
        }
        c.io_write(COMMAND_PORT, &[0xD4]); c.io_write(DATA_PORT, &[0xF4]);
        read_all(&c);
        assert!(c.key("KeyA", true));
        assert!(c.key("KeyA", false));
        c.mouse(5, -3, 1, Some(1));
        let saved = c.saved();

        let (other, lines) = controller();
        other.restore(&serde_json::from_str(&saved.to_string()).unwrap()).unwrap();
        assert!(lines.lock().unwrap().is_empty(), "restoring raises no line by itself");
        assert_eq!(other.saved(), saved);
        assert_eq!(read_all(&other), read_all(&c));

        let (bare, _) = controller();
        assert!(bare.restore(&serde_json::Value::Null).is_err());
    }
}
