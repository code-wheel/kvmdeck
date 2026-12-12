//! Text to key presses, in the key names the KVM's server uses (its keymap.csv "web_name" column, US layout).

/// One step to send: a key going down (true) or coming up (false).
pub type Step = (&'static str, bool);

const LETTERS: [&str; 26] = [
    "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL", "KeyM", "KeyN", "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS",
    "KeyT", "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ",
];
const DIGITS: [&str; 10] = ["Digit0", "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9"];

/// Every key name the server knows (its keymap.csv, read 2026-12-12). What we send must be one of these.
const SERVER_KEYS: &str = "KeyA KeyB KeyC KeyD KeyE KeyF KeyG KeyH KeyI KeyJ KeyK KeyL KeyM KeyN KeyO KeyP KeyQ KeyR KeyS KeyT KeyU KeyV KeyW KeyX KeyY KeyZ Digit1 Digit2 Digit3 Digit4 Digit5 Digit6 Digit7 Digit8 Digit9 Digit0 Enter Escape Backspace Tab Space Minus Equal BracketLeft BracketRight Backslash Semicolon Quote Backquote Comma Period Slash CapsLock F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 F11 F12 PrintScreen Insert Home PageUp Delete End PageDown ArrowRight ArrowLeft ArrowDown ArrowUp ControlLeft ShiftLeft AltLeft MetaLeft ControlRight ShiftRight AltRight MetaRight Pause ScrollLock NumLock ContextMenu NumpadDivide NumpadMultiply NumpadSubtract NumpadAdd NumpadEnter Numpad1 Numpad2 Numpad3 Numpad4 Numpad5 Numpad6 Numpad7 Numpad8 Numpad9 Numpad0 NumpadDecimal Power IntlBackslash IntlYen IntlRo KanaMode Convert NonConvert";

/// The server's own spelling of a key name, if it knows that key.
pub fn known(name: &str) -> Option<&'static str> {
    SERVER_KEYS.split(' ').find(|key| *key == name)
}

/// The key for one character and whether Shift is held for it. None: a character we cannot type yet.
pub fn key_for(c: char) -> Option<(&'static str, bool)> {
    Some(match c {
        'a'..='z' => (LETTERS[(c as u8 - b'a') as usize], false),
        'A'..='Z' => (LETTERS[(c as u8 - b'A') as usize], true),
        '0'..='9' => (DIGITS[(c as u8 - b'0') as usize], false),
        ' ' => ("Space", false),
        '\n' => ("Enter", false),
        '\t' => ("Tab", false),
        '-' => ("Minus", false),
        '=' => ("Equal", false),
        '[' => ("BracketLeft", false),
        ']' => ("BracketRight", false),
        '\\' => ("Backslash", false),
        ';' => ("Semicolon", false),
        '\'' => ("Quote", false),
        '`' => ("Backquote", false),
        ',' => ("Comma", false),
        '.' => ("Period", false),
        '/' => ("Slash", false),
        '!' => ("Digit1", true),
        '@' => ("Digit2", true),
        '#' => ("Digit3", true),
        '$' => ("Digit4", true),
        '%' => ("Digit5", true),
        '^' => ("Digit6", true),
        '&' => ("Digit7", true),
        '*' => ("Digit8", true),
        '(' => ("Digit9", true),
        ')' => ("Digit0", true),
        '_' => ("Minus", true),
        '+' => ("Equal", true),
        '{' => ("BracketLeft", true),
        '}' => ("BracketRight", true),
        '|' => ("Backslash", true),
        ':' => ("Semicolon", true),
        '"' => ("Quote", true),
        '~' => ("Backquote", true),
        '<' => ("Comma", true),
        '>' => ("Period", true),
        '?' => ("Slash", true),
        _ => return None,
    })
}

/// The whole text as steps. Every key that goes down comes up again, Shift included.
/// A character we cannot type stops the whole text: nothing is left out silently.
pub fn steps_for(text: &str) -> Result<Vec<Step>, String> {
    let mut out = Vec::new();
    for c in text.chars() {
        let (key, shift) = key_for(c).ok_or_else(|| format!("cannot type the character {c:?} yet (US layout keys only)"))?;
        if shift {
            out.push(("ShiftLeft", true));
        }
        out.push((key, true));
        out.push((key, false));
        if shift {
            out.push(("ShiftLeft", false));
        }
    }
    Ok(out)
}

/// Keys pressed together, written with + between them, like ControlLeft+AltLeft+Delete.
/// They go down in the order written and come up in the reverse. One key alone is just a tap.
pub fn chord(names: &str) -> Result<Vec<Step>, String> {
    let mut keys: Vec<&'static str> = Vec::new();
    for name in names.split('+') {
        let key = known(name).ok_or(format!("{name:?} is not a key name the KVM knows (in {names:?})"))?;
        if keys.contains(&key) {
            return Err(format!("{key} is in {names:?} twice"));
        }
        keys.push(key);
    }
    Ok(keys.iter().map(|key| (*key, true)).chain(keys.iter().rev().map(|key| (*key, false))).collect())
}

/// A release for every key the server knows, and no press: lets go of any key that is stuck down.
pub fn release_all() -> Vec<Step> {
    SERVER_KEYS.split(' ').map(|key| (key, false)).collect()
}

/// The message the server takes for one step (its documented JSON form).
pub fn message(step: Step) -> String {
    serde_json::json!({ "event_type": "key", "event": { "key": step.0, "state": step.1 } }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_typeable_character_maps_to_a_key_the_server_knows() {
        let known: Vec<&str> = SERVER_KEYS.split(' ').collect();
        let mut typeable = 0;
        for c in (0u8..=127).map(char::from) {
            if let Some((key, _)) = key_for(c) {
                typeable += 1;
                assert!(known.contains(&key), "{c:?} maps to {key}, which the server does not know");
            }
        }
        assert_eq!(typeable, 97, "the 95 printable ASCII characters, Enter and Tab");
    }

    #[test]
    fn only_the_servers_key_names_are_known() {
        assert_eq!(known("F2"), Some("F2"));
        assert_eq!(known("ControlLeft"), Some("ControlLeft"));
        assert_eq!(known("a"), None);
        assert_eq!(known("keya"), None);
        assert_eq!(known(""), None);
    }

    #[test]
    fn release_all_lets_go_of_every_key_and_presses_none() {
        let steps = release_all();
        assert_eq!(steps.len(), 111, "one for each key in the server's list");
        assert!(steps.iter().all(|step| !step.1), "a release must never press");
        for key in ["KeyW", "ControlLeft", "ShiftRight", "MetaLeft", "Space"] {
            assert!(steps.contains(&(key, false)), "{key} is not released");
        }
    }

    #[test]
    fn keys_pressed_together_go_down_in_order_and_come_up_in_reverse() {
        assert_eq!(
            chord("ControlLeft+AltLeft+Delete").unwrap(),
            vec![("ControlLeft", true), ("AltLeft", true), ("Delete", true), ("Delete", false), ("AltLeft", false), ("ControlLeft", false)]
        );
        assert_eq!(chord("Enter").unwrap(), vec![("Enter", true), ("Enter", false)], "one key alone is a tap");
        assert!(chord("ControlLeft+Del").unwrap_err().contains("\"Del\""), "a name the KVM does not know is named");
        assert!(chord("KeyA+KeyA").unwrap_err().contains("twice"));
        assert!(chord("ControlLeft+").is_err(), "a + with nothing after it is not a key");
    }

    #[test]
    fn a_plain_letter_is_down_then_up() {
        assert_eq!(steps_for("a").unwrap(), vec![("KeyA", true), ("KeyA", false)]);
    }

    #[test]
    fn a_shifted_character_holds_shift_around_the_key_only() {
        assert_eq!(
            steps_for("A!").unwrap(),
            vec![
                ("ShiftLeft", true),
                ("KeyA", true),
                ("KeyA", false),
                ("ShiftLeft", false),
                ("ShiftLeft", true),
                ("Digit1", true),
                ("Digit1", false),
                ("ShiftLeft", false),
            ]
        );
    }

    #[test]
    fn every_key_that_goes_down_comes_up() {
        let steps = steps_for("The quick brown fox jumps over the lazy dog 1234567890 ~!@#$%^&*()_+{}|:\"<>?").unwrap();
        let mut down: Vec<&str> = Vec::new();
        for (key, state) in steps {
            if state {
                assert!(!down.contains(&key), "{key} pressed while already down");
                down.push(key);
            } else {
                let at = down.iter().position(|k| *k == key).unwrap_or_else(|| panic!("{key} released while not down"));
                down.remove(at);
            }
        }
        assert!(down.is_empty(), "left down at the end: {down:?}");
    }

    #[test]
    fn a_character_we_cannot_type_stops_the_text() {
        let err = steps_for("ok é").unwrap_err();
        assert!(err.contains('é'), "{err}");
    }

    #[test]
    fn the_message_is_the_servers_json_form() {
        let v: serde_json::Value = serde_json::from_str(&message(("KeyA", true))).unwrap();
        assert_eq!(v, serde_json::json!({ "event_type": "key", "event": { "key": "KeyA", "state": true } }));
        let v: serde_json::Value = serde_json::from_str(&message(("ShiftLeft", false))).unwrap();
        assert_eq!(v["event"]["state"], false);
    }
}
