//! What the viewer tells the far computer for what you do in its window: which key, where the mouse is,
//! and what has to be let go. No window code here, so all of it can be tested.

use winit::keyboard::KeyCode;

/// The server's name for a physical key. Position, not character: the far computer applies its own layout.
pub fn key_name(code: KeyCode) -> Option<&'static str> {
    let name = format!("{code:?}");
    crate::keys::known(match name.as_str() {
        "SuperLeft" => "MetaLeft",
        "SuperRight" => "MetaRight",
        other => other,
    })
}

pub fn button_message(button: &str, down: bool) -> String {
    serde_json::json!({ "event_type": "mouse_button", "event": { "button": button, "state": down } }).to_string()
}

pub fn move_message(to: (i32, i32)) -> String {
    serde_json::json!({ "event_type": "mouse_move", "event": { "to": { "x": to.0, "y": to.1 } } }).to_string()
}

pub fn wheel_message(delta: (i32, i32)) -> String {
    serde_json::json!({ "event_type": "mouse_wheel", "event": { "delta": { "x": delta.0, "y": delta.1 } } }).to_string()
}

/// The keys and mouse buttons we have told the far computer are down.
/// The far computer must never be left holding one that nobody here is holding.
#[derive(Default)]
pub struct Held {
    keys: Vec<&'static str>,
    buttons: Vec<&'static str>,
}

impl Held {
    /// A key went down here. Returns the message to send, or None for a key we already said is down.
    pub fn key_down(&mut self, key: &'static str) -> Option<String> {
        if self.keys.contains(&key) {
            return None;
        }
        self.keys.push(key);
        Some(crate::keys::message((key, true)))
    }

    /// A key came up here. Returns the message to send, or None for a key we never said was down.
    pub fn key_up(&mut self, key: &'static str) -> Option<String> {
        let at = self.keys.iter().position(|k| *k == key)?;
        self.keys.remove(at);
        Some(crate::keys::message((key, false)))
    }

    pub fn button_down(&mut self, button: &'static str) -> Option<String> {
        if self.buttons.contains(&button) {
            return None;
        }
        self.buttons.push(button);
        Some(button_message(button, true))
    }

    pub fn button_up(&mut self, button: &'static str) -> Option<String> {
        let at = self.buttons.iter().position(|b| *b == button)?;
        self.buttons.remove(at);
        Some(button_message(button, false))
    }

    /// Let go of everything: the messages to send, newest first. Nothing is down after this.
    pub fn let_go(&mut self) -> Vec<String> {
        let buttons = self.buttons.drain(..).rev().map(|b| button_message(b, false));
        let keys = self.keys.drain(..).rev().map(|k| crate::keys::message((k, false)));
        buttons.chain(keys).collect()
    }

    /// Whether `key`, going down now, is the one key the window keeps for itself: the 0 of Ctrl+Alt+0, which
    /// brings the window back to the far screen's own size. It is not passed on, and so neither is its
    /// release. The Ctrl and Alt before it were, as every key is when it goes down: the far computer sees
    /// them pressed and let go with nothing between.
    pub fn is_own_size_key(&self, key: &str) -> bool {
        let down = |names: [&str; 2]| names.iter().any(|name| self.keys.contains(name));
        key == "Digit0" && down(["ControlLeft", "ControlRight"]) && down(["AltLeft", "AltRight"])
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty()
    }
}

/// A place in the window: left, top, width, height.
pub type Rect = (u32, u32, u32, u32);

/// Where the picture sits in the window: as large as fits, the same shape, in the middle.
pub fn picture_rect(window: (u32, u32), picture: (u32, u32)) -> Rect {
    let (ww, wh, pw, ph) = (window.0 as u64, window.1 as u64, picture.0.max(1) as u64, picture.1.max(1) as u64);
    let (w, h) = if ww * ph <= wh * pw { (ww, (ww * ph / pw).max(1)) } else { ((wh * pw / ph).max(1), wh) };
    (((ww - w.min(ww)) / 2) as u32, ((wh - h.min(wh)) / 2) as u32, w.min(ww) as u32, h.min(wh) as u32)
}

/// A position in the window as the server's mouse position: -32768 to 32767 across the picture, each way.
/// None when the position is outside the picture.
pub fn far_position(at: (f64, f64), rect: Rect) -> Option<(i32, i32)> {
    let (x, y) = (at.0 - rect.0 as f64, at.1 - rect.1 as f64);
    if rect.2 == 0 || rect.3 == 0 || x < 0.0 || y < 0.0 || x >= rect.2 as f64 || y >= rect.3 as f64 {
        return None;
    }
    let scale = |v: f64, size: u32| (-32768.0 + (v / (size.max(2) - 1) as f64).min(1.0) * 65535.0).round() as i32;
    Some((scale(x, rect.2), scale(y, rect.3)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(message: &str) -> (String, String, bool) {
        let v: serde_json::Value = serde_json::from_str(message).unwrap();
        let name = v["event"]["key"].as_str().or(v["event"]["button"].as_str()).unwrap().to_string();
        (v["event_type"].as_str().unwrap().to_string(), name, v["event"]["state"].as_bool().unwrap())
    }

    #[test]
    fn physical_keys_get_the_servers_names() {
        assert_eq!(key_name(KeyCode::KeyA), Some("KeyA"));
        assert_eq!(key_name(KeyCode::Digit0), Some("Digit0"));
        assert_eq!(key_name(KeyCode::ShiftRight), Some("ShiftRight"));
        assert_eq!(key_name(KeyCode::SuperLeft), Some("MetaLeft"));
        assert_eq!(key_name(KeyCode::SuperRight), Some("MetaRight"));
        assert_eq!(key_name(KeyCode::ArrowUp), Some("ArrowUp"));
        assert_eq!(key_name(KeyCode::NumpadEnter), Some("NumpadEnter"));
        assert_eq!(key_name(KeyCode::F12), Some("F12"));
        assert_eq!(key_name(KeyCode::F13), None, "a key the server has no name for is not sent");
    }

    #[test]
    fn every_key_on_an_ordinary_keyboard_has_a_name() {
        use KeyCode::*;
        let keys = [
            Escape,
            F1,
            F2,
            F3,
            F4,
            F5,
            F6,
            F7,
            F8,
            F9,
            F10,
            F11,
            F12,
            PrintScreen,
            ScrollLock,
            Pause,
            Backquote,
            Digit1,
            Digit2,
            Digit3,
            Digit4,
            Digit5,
            Digit6,
            Digit7,
            Digit8,
            Digit9,
            Digit0,
            Minus,
            Equal,
            Backspace,
            Tab,
            KeyQ,
            KeyW,
            KeyE,
            KeyR,
            KeyT,
            KeyY,
            KeyU,
            KeyI,
            KeyO,
            KeyP,
            BracketLeft,
            BracketRight,
            Backslash,
            CapsLock,
            KeyA,
            KeyS,
            KeyD,
            KeyF,
            KeyG,
            KeyH,
            KeyJ,
            KeyK,
            KeyL,
            Semicolon,
            Quote,
            Enter,
            ShiftLeft,
            KeyZ,
            KeyX,
            KeyC,
            KeyV,
            KeyB,
            KeyN,
            KeyM,
            Comma,
            Period,
            Slash,
            ShiftRight,
            ControlLeft,
            SuperLeft,
            AltLeft,
            Space,
            AltRight,
            SuperRight,
            ContextMenu,
            ControlRight,
            Insert,
            Home,
            PageUp,
            Delete,
            End,
            PageDown,
            ArrowUp,
            ArrowLeft,
            ArrowDown,
            ArrowRight,
            NumLock,
            NumpadDivide,
            NumpadMultiply,
            NumpadSubtract,
            NumpadAdd,
            NumpadEnter,
            NumpadDecimal,
            Numpad0,
            Numpad1,
            Numpad2,
            Numpad3,
            Numpad4,
            Numpad5,
            Numpad6,
            Numpad7,
            Numpad8,
            Numpad9,
        ];
        for key in keys {
            assert!(key_name(key).is_some(), "{key:?} has no name to send");
        }
        let names: std::collections::HashSet<_> = keys.iter().map(|k| key_name(*k).unwrap()).collect();
        assert_eq!(names.len(), keys.len(), "two keys share a name");
    }

    #[test]
    fn a_key_held_down_is_sent_once_and_let_go_once() {
        let mut held = Held::default();
        assert_eq!(kind(&held.key_down("KeyA").unwrap()), ("key".into(), "KeyA".into(), true));
        assert!(held.key_down("KeyA").is_none(), "the keyboard's own repeat must not press again");
        assert_eq!(kind(&held.key_up("KeyA").unwrap()), ("key".into(), "KeyA".into(), false));
        assert!(held.key_up("KeyA").is_none(), "a second release is not sent");
        assert!(held.key_up("KeyB").is_none(), "a release for a key we never pressed is not sent");
        assert!(held.is_empty());
    }

    #[test]
    fn letting_go_releases_everything_newest_first_and_leaves_nothing() {
        let mut held = Held::default();
        held.key_down("ControlLeft");
        held.key_down("ShiftLeft");
        held.key_down("KeyW");
        held.button_down("left");
        let sent: Vec<_> = held.let_go().iter().map(|m| kind(m)).collect();
        assert_eq!(
            sent,
            vec![
                ("mouse_button".into(), "left".into(), false),
                ("key".into(), "KeyW".into(), false),
                ("key".into(), "ShiftLeft".into(), false),
                ("key".into(), "ControlLeft".into(), false),
            ]
        );
        assert!(held.is_empty());
        assert!(held.let_go().is_empty(), "nothing is released twice");
        assert!(held.key_down("KeyW").is_some(), "a key can be pressed again after being let go");
    }

    #[test]
    fn ctrl_alt_0_is_kept_by_the_window_and_nothing_else_is() {
        let mut held = Held::default();
        assert!(!held.is_own_size_key("Digit0"), "a plain 0 goes to the far computer");
        held.key_down("ControlLeft");
        assert!(!held.is_own_size_key("Digit0"), "Ctrl+0 goes to the far computer");
        held.key_down("AltRight");
        assert!(held.is_own_size_key("Digit0"));
        assert!(!held.is_own_size_key("Digit1"), "Ctrl+Alt+1 goes to the far computer");
        assert!(!held.is_own_size_key("Numpad0"), "Ctrl+Alt with the keypad's 0 goes to the far computer");
        held.key_up("ControlLeft");
        held.key_down("ControlRight");
        assert!(held.is_own_size_key("Digit0"), "either Ctrl, either Alt");
        held.key_up("AltRight");
        held.key_down("ShiftLeft");
        assert!(!held.is_own_size_key("Digit0"), "Ctrl+Shift+0 goes to the far computer");
    }

    #[test]
    fn the_picture_keeps_its_shape_and_sits_in_the_middle() {
        assert_eq!(picture_rect((1600, 900), (2560, 1440)), (0, 0, 1600, 900), "same shape: fills the window");
        assert_eq!(picture_rect((1600, 1200), (2560, 1440)), (0, 150, 1600, 900), "taller window: bars above and below");
        assert_eq!(picture_rect((2000, 900), (2560, 1440)), (200, 0, 1600, 900), "wider window: bars left and right");
        assert_eq!(picture_rect((0, 0), (2560, 1440)), (0, 0, 0, 0));
        assert_eq!(picture_rect((800, 600), (0, 0)).2, 600, "a picture with no size yet does not divide by zero");
    }

    #[test]
    fn the_mouse_reaches_every_corner_of_the_far_screen_and_nothing_outside_the_picture() {
        let rect = (200, 0, 1600, 900);
        assert_eq!(far_position((200.0, 0.0), rect), Some((-32768, -32768)), "top left");
        assert_eq!(far_position((1799.0, 899.0), rect), Some((32767, 32767)), "bottom right");
        let middle = far_position((1000.0, 450.0), rect).unwrap();
        assert!(middle.0.abs() < 60 && middle.1.abs() < 60, "the middle is the middle: {middle:?}");
        assert_eq!(far_position((600.0, 0.0), rect), Some((-16374, -32768)), "a quarter across, at the top: across and down are not mixed up");
        assert_eq!(far_position((200.0, 449.0), rect), Some((-32768, -37)), "at the left edge, half way down");
        assert_eq!(far_position((199.0, 100.0), rect), None, "in the bar on the left");
        assert_eq!(far_position((1800.0, 100.0), rect), None, "in the bar on the right");
        assert_eq!(far_position((500.0, 900.0), rect), None, "below the picture");
        assert_eq!(far_position((10.0, 10.0), (0, 0, 0, 0)), None, "no picture yet");
    }

    #[test]
    fn mouse_messages_are_the_servers_json_form() {
        let v: serde_json::Value = serde_json::from_str(&move_message((-5, 7))).unwrap();
        assert_eq!(v, serde_json::json!({ "event_type": "mouse_move", "event": { "to": { "x": -5, "y": 7 } } }));
        let v: serde_json::Value = serde_json::from_str(&wheel_message((0, -5))).unwrap();
        assert_eq!(v, serde_json::json!({ "event_type": "mouse_wheel", "event": { "delta": { "x": 0, "y": -5 } } }));
        let v: serde_json::Value = serde_json::from_str(&button_message("right", true)).unwrap();
        assert_eq!(v, serde_json::json!({ "event_type": "mouse_button", "event": { "button": "right", "state": true } }));
    }
}
