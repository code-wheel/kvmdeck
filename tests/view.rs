//! The window, end to end, with no device: the real `kvmdeck view` against the stand-in KVM.
//! Real key presses, mouse moves and clicks are made with xdotool; the stand-in writes down what reaches it;
//! a screenshot checks the picture.
//!
//! It makes real input, so it must never run on a desktop someone is using. `e2e/view-test.sh` runs it on a
//! private, hidden screen (Xvfb), and it refuses to start anywhere else:
//!
//!     bash e2e/view-test.sh

mod common;

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::*;

fn xdo(args: &[&str]) -> String {
    let out = Command::new("xdotool").args(args).output().expect("xdotool is needed for this test");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn python(script: &str, args: &[&str]) -> String {
    let out = Command::new("python3").arg("-c").arg(script).args(args).output().expect("python3 is needed for this test");
    assert!(out.status.success(), "a helper script failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn wait_for(what: &str, seconds: u64, mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(seconds);
    while !ready() {
        assert!(Instant::now() < until, "waited {seconds} s for: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Ask a window to close, the way a desktop does when you click its close button.
const ASK_TO_CLOSE: &str = r#"
import ctypes, sys
x = ctypes.CDLL("libX11.so.6")
x.XOpenDisplay.restype = ctypes.c_void_p
x.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
x.XInternAtom.restype = ctypes.c_ulong
x.XSendEvent.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_long, ctypes.c_void_p]
x.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
class Message(ctypes.Structure):
    _fields_ = [("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int), ("display", ctypes.c_void_p),
                ("window", ctypes.c_ulong), ("message_type", ctypes.c_ulong), ("format", ctypes.c_int), ("data", ctypes.c_long * 5)]
class Event(ctypes.Union):
    _fields_ = [("message", Message), ("pad", ctypes.c_long * 24)]
display, window = x.XOpenDisplay(None), int(sys.argv[1])
event = Event()
event.message.type, event.message.window, event.message.format = 33, window, 32
event.message.message_type = x.XInternAtom(display, b"WM_PROTOCOLS", 0)
event.message.data[0] = x.XInternAtom(display, b"WM_DELETE_WINDOW", 0)
x.XSendEvent(display, window, 0, 0, ctypes.byref(event))
# Wait until the X server has taken the request, not only until it is sent. A script that exits straight after
# sending can be dropped by a busy server before it reads the request, and the window never hears it (a CI stall,
# 2026-12-22: 12 of 40 runs on two busy cores, none with this wait).
x.XSync(display, 0)
"#;

/// The colours at the middle of each quarter of a part of the screen. Keeps the screenshot too.
const QUARTERS: &str = r#"
import sys
from PIL import ImageGrab
x, y, w, h = map(int, sys.argv[1:5])
picture = ImageGrab.grab(bbox=(x, y, x + w, y + h))
picture.save(sys.argv[5])
for px, py in ((w // 4, h // 4), (3 * w // 4, h // 4), (w // 4, 3 * h // 4), (3 * w // 4, 3 * h // 4)):
    print(*picture.getpixel((px, py))[:3])
"#;

/// Paint a red square in the middle of a window from outside it, or (`uncover`) tell the window that its middle
/// was uncovered. The program knows nothing of the paint, so it stays until the program draws again.
const DAUB: &str = r#"
import ctypes, sys
x = ctypes.CDLL("libX11.so.6")
x.XOpenDisplay.restype = ctypes.c_void_p
x.XCreateGC.restype = ctypes.c_void_p
x.XCreateGC.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_void_p]
x.XSetForeground.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_ulong]
x.XFillRectangle.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_uint, ctypes.c_uint]
x.XClearArea.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int, ctypes.c_uint, ctypes.c_uint, ctypes.c_int]
x.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
display, window, left, top = x.XOpenDisplay(None), int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])
if sys.argv[4] == "uncover":
    x.XClearArea(display, window, left, top, 20, 20, 1)
else:
    gc = x.XCreateGC(display, window, 0, None)
    x.XSetForeground(display, gc, 0xff0000)
    x.XFillRectangle(display, window, gc, left, top, 20, 20)
x.XSync(display, 0)
"#;

/// How tall the strip under the picture is (src/strip.rs, at a scale of 1).
const STRIP: i32 = 28;

/// The window under test. When it goes, the program is stopped and held test keys are let go.
struct Window {
    child: Child,
    id: String,
}

impl Window {
    fn open(fake: &Fake, settings: &std::path::Path) -> Window {
        Window::open_with(fake, settings, &[])
    }

    fn open_with(fake: &Fake, settings: &std::path::Path, more: &[&str]) -> Window {
        let window = Window::start(fake, settings, more);
        wait_for("the first pictures", 15, || window.title().contains("pictures a second"));
        window.take_keyboard();
        window
    }

    /// Start the program and find its window, without waiting for a picture in it.
    ///
    /// These tests read the window's state off its title bar, so they ask for the title that says everything.
    fn start(fake: &Fake, settings: &std::path::Path, more: &[&str]) -> Window {
        Window::launch(fake, settings, &[&["--full-title"], more].concat())
    }

    /// The same, with only the options given: the title is then the short one a person gets.
    fn launch(fake: &Fake, settings: &std::path::Path, options: &[&str]) -> Window {
        assert!(
            std::env::var("KVMDECK_PRIVATE_SCREEN").is_ok(),
            "this test makes real key presses and mouse clicks: run it with `bash e2e/view-test.sh`, which gives it a private screen"
        );
        let child = Command::new(env!("CARGO_BIN_EXE_kvmdeck"))
            .args(["view", &fake.host()])
            .args(options)
            .env("XDG_CONFIG_HOME", settings)
            // The icon and its desktop entry go under here, not into the real home of whoever runs the tests.
            .env("XDG_DATA_HOME", settings.join("share"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (pid, title) = (child.id().to_string(), format!("kvmdeck: {}", fake.host()));
        let mut window = Window { child, id: String::new() };
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            // A desktop may make a frame window with the same title, so ask for the one our own program owns.
            window.id = xdo(&["search", "--all", "--pid", &pid, "--name", &title]).lines().next().unwrap_or("").to_string();
            if !window.id.is_empty() {
                break;
            }
            // If it has not opened, say what the program itself said: that is the reason.
            if let Some(code) = window.ended() {
                let mut said = String::new();
                std::io::Read::read_to_string(window.child.stderr.as_mut().unwrap(), &mut said).ok();
                panic!("kvmdeck ended (code {code}) before its window opened: {said}");
            }
            assert!(Instant::now() < until, "waited 15 s for the window to open, and kvmdeck is still running");
            std::thread::sleep(Duration::from_millis(20));
        }
        window
    }

    fn title(&self) -> String {
        xdo(&["getwindowname", &self.id])
    }

    fn take_keyboard(&self) {
        xdo(&["windowfocus", "--sync", &self.id]);
        wait_for("the window to get the keyboard", 5, || xdo(&["getwindowfocus"]) == self.id && self.title().contains("go to the far computer"));
    }

    /// Real input, but only while our own window has the keyboard.
    fn input(&self, args: &[&str]) {
        assert_eq!(xdo(&["getwindowfocus"]), self.id, "the test window lost the keyboard: stopping before typing anywhere else");
        xdo(args);
    }

    /// Put the real mouse pointer at a place inside the window.
    fn point(&self, x: i32, y: i32) {
        self.input(&["mousemove", "--window", &self.id, &x.to_string(), &y.to_string()]);
    }

    /// Left, top, width, height of the picture's part of the window, on the screen: its inside, less the strip.
    fn place(&self) -> (i32, i32, i32, i32) {
        let out = Command::new("xwininfo").args(["-id", &self.id]).output().expect("xwininfo is needed for this test");
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let value = |name: &str| text.lines().find_map(|l| l.trim().strip_prefix(name)).and_then(|v| v.trim().parse::<i32>().ok()).unwrap();
        (value("Absolute upper-left X:"), value("Absolute upper-left Y:"), value("Width:"), value("Height:") - STRIP)
    }

    fn ended(&mut self) -> Option<i32> {
        self.child.try_wait().unwrap().map(|status| status.code().unwrap_or(-1))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        xdo(&["keyup", "Shift_L", "keyup", "a"]);
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// The colours the window shows at the middle of each of its quarters, read back from the screen.
fn quarters(window: &Window) -> Vec<Vec<i32>> {
    let (x, y, w, h) = window.place();
    assert!((w * 9 - h * 16).abs() <= 16, "the window should open 16 by 9, it is {w}x{h}");
    let kept = format!("{}/window.png", env!("CARGO_TARGET_TMPDIR")); // what the window looked like, to look at after
    let shot = python(QUARTERS, &[&x.to_string(), &y.to_string(), &w.to_string(), &h.to_string(), &kept]);
    let seen: Vec<Vec<i32>> = shot.lines().map(|l| l.split(' ').map(|v| v.parse().unwrap()).collect()).collect();
    assert_eq!(seen.len(), 4);
    seen
}

/// The window shows no picture at all: all of it is the dark of its own background.
fn is_dark(window: &Window) -> bool {
    quarters(window).iter().all(|got| got.iter().all(|part| (part - 0x20).abs() <= 8))
}

/// What the window's title says when the far computer sends the KVM no picture.
const NO_PICTURE: &str = "the far computer sends no picture: its screen is asleep, off, or unplugged";

/// The window shows the stand-in's far screen: its four plain blocks, the right way up, in the right colours.
fn assert_picture(window: &Window) {
    let seen = quarters(window);
    for (block, (got, want)) in seen.iter().zip(PICTURE_BLOCKS).enumerate() {
        let off = got.iter().zip(want).map(|(g, w)| (g - w as i32).abs()).max().unwrap();
        assert!(off <= 40, "block {block} of the picture is {got:?} on screen, the far screen shows {want:?}");
    }
}

/// The megabits a second the title reports for the picture.
fn megabits(title: &str) -> f64 {
    title.split(" Mbit/s").next().and_then(|before| before.rsplit(", ").next()).and_then(|number| number.parse().ok()).unwrap_or(0.0)
}

fn keys(fake: &Fake) -> Vec<(String, bool)> {
    fake.events()
}

fn kinds(fake: &Fake, kind: &str) -> Vec<serde_json::Value> {
    fake.seen.lock().unwrap().all.iter().filter(|(k, _)| k == kind).map(|(_, body)| body.clone()).collect()
}

fn key(name: &str, down: bool) -> (String, bool) {
    (name.to_string(), down)
}

fn last_move(fake: &Fake) -> (i64, i64) {
    let moves = kinds(fake, "mouse_move");
    let last = moves.last().expect("no mouse move reached the far computer");
    (last["to"]["x"].as_i64().unwrap(), last["to"]["y"].as_i64().unwrap())
}

#[test]
#[ignore = "makes real key presses and mouse clicks: run it with e2e/view-test.sh"]
fn the_window_shows_the_picture_and_carries_keys_and_mouse_and_lets_go_when_it_loses_the_keyboard() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let mut window = Window::open(&fake, &dir);

    // The picture comes live, and is the far screen's: four plain blocks, read back from this screen.
    let (_, _, w, h) = window.place();
    assert!(window.title().contains(", live H.264, "), "the picture should be the KVM's H.264 video: {}", window.title());
    assert!(window.title().contains(" Mbit/s"), "the title should say how much data the picture takes: {}", window.title());
    {
        let seen = fake.seen.lock().unwrap();
        assert!(seen.video_frames_sent > 0);
        assert!(
            seen.params_set.starts_with(&["gl_webrtc=false".to_string(), "video_format=0".to_string()]),
            "the KVM must be switched to its standard video, and to H.264, before its H.264 route is used: {:?}",
            seen.params_set
        );
        assert_eq!((seen.live_pictures_sent, seen.pictures_served), (0, 0), "with H.264 video, neither the JPEG run nor stills should be asked for");
    }
    assert_picture(&window);

    // A plain key: down, then up.
    window.input(&["key", "a"]);
    wait_for("KeyA down and up", 5, || keys(&fake) == vec![key("KeyA", true), key("KeyA", false)]);

    // A key held long enough for the keyboard to repeat it: still one press and one release.
    window.input(&["keydown", "a"]);
    std::thread::sleep(Duration::from_millis(900));
    window.input(&["keyup", "a"]);
    wait_for("the held key to come up", 5, || keys(&fake).len() >= 4);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(keys(&fake)[2..], [key("KeyA", true), key("KeyA", false)], "a held key must be one press, not many");

    // Shift held around another key: sent by position, in the order pressed.
    window.input(&["keydown", "Shift_L", "key", "1", "keyup", "Shift_L"]);
    wait_for("Shift and 1", 5, || keys(&fake).len() >= 8);
    assert_eq!(keys(&fake)[4..], [key("ShiftLeft", true), key("Digit1", true), key("Digit1", false), key("ShiftLeft", false)]);

    // The mouse: the middle of the window is the middle of the far screen, the corner is the corner.
    // (One dot of this window is about 51 steps across and 91 down.)
    window.point(w / 2, h / 2);
    wait_for("a mouse move to the middle", 5, || !kinds(&fake, "mouse_move").is_empty() && last_move(&fake).0.abs() < 200 && last_move(&fake).1.abs() < 200);
    window.point(0, 0);
    wait_for("a mouse move to the top left corner", 5, || last_move(&fake) == (-32768, -32768));
    window.point(w - 1, h - 1);
    wait_for("a mouse move to the bottom right corner", 5, || last_move(&fake) == (32767, 32767));

    window.point(w / 4, 3 * h / 4);
    wait_for("a mouse move to a quarter across and three quarters down", 5, || {
        (last_move(&fake).0 + 16384).abs() < 200 && (last_move(&fake).1 - 16384).abs() < 200
    });

    // A click, after moving: the far computer hears where, then down, then up.
    window.point(3 * w / 4, 3 * h / 4);
    window.input(&["click", "1"]);
    wait_for("a left click", 5, || kinds(&fake, "mouse_button").len() >= 2);
    assert_eq!(kinds(&fake, "mouse_button"), vec![serde_json::json!({"button": "left", "state": true}), serde_json::json!({"button": "left", "state": false})]);
    let all = fake.seen.lock().unwrap().all.clone();
    let press = all.iter().position(|(k, _)| k == "mouse_button").unwrap();
    let (kind, at) = &all[press - 1];
    assert_eq!(kind, "mouse_move", "the click must come right after the move that says where");
    let (cx, cy) = (at["to"]["x"].as_i64().unwrap(), at["to"]["y"].as_i64().unwrap());
    assert!((cx - 16384).abs() < 200 && (cy - 16384).abs() < 200, "the click landed at {cx},{cy}, not three quarters across and down (16384,16384)");

    // The wheel: up, then down. A wheel click made by xdotool reaches the window as two steps (its press and
    // its release); a real wheel is reported by its turning instead. So: the direction, and nothing stray.
    window.input(&["click", "4"]);
    window.input(&["click", "5"]);
    std::thread::sleep(Duration::from_millis(600));
    let up = serde_json::json!({"delta": {"x": 0, "y": 5}});
    let down = serde_json::json!({"delta": {"x": 0, "y": -5}});
    assert_eq!(kinds(&fake, "mouse_wheel"), [up.clone(), up, down.clone(), down], "wheel up must scroll up and wheel down must scroll down");

    // Shift goes down, then another window takes the keyboard. Shift is still down here, and its release will
    // never reach our window. The far computer must be told to let go anyway.
    let before = keys(&fake).len();
    window.input(&["keydown", "Shift_L"]);
    wait_for("Shift down", 5, || keys(&fake).len() == before + 1);
    let mut other =
        Command::new("zenity").args(["--info", "--title=kvmdeck view test: another window", "--text=taking the keyboard for a moment"]).spawn().unwrap();
    let mut other_id = String::new();
    wait_for("the other window", 15, || {
        other_id =
            xdo(&["search", "--all", "--pid", &other.id().to_string(), "--name", "kvmdeck view test: another window"]).lines().next().unwrap_or("").to_string();
        !other_id.is_empty()
    });
    xdo(&["windowfocus", "--sync", &other_id]);
    wait_for("Shift to be let go on the far computer", 5, || keys(&fake).len() == before + 2);
    assert_eq!(keys(&fake)[before..], [key("ShiftLeft", true), key("ShiftLeft", false)]);
    assert!(window.title().contains("click here"), "the title should say the keyboard is elsewhere: {}", window.title());

    // The window gets the keyboard back while Shift is still down here (think of the Alt in Alt+Tab).
    // That is not a key press for the far computer, and neither is its release.
    window.take_keyboard();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(keys(&fake).len(), before + 2, "a key already down when the window gets the keyboard must not be pressed on the far computer");
    window.input(&["keyup", "Shift_L"]);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(keys(&fake).len(), before + 2, "its release must not be sent either");

    // The same for a mouse button: held on the picture when the keyboard goes elsewhere, it is let go on the
    // far computer at once, and the real release later is not sent a second time.
    let buttons = kinds(&fake, "mouse_button").len();
    window.point(w / 2, h / 2);
    window.input(&["mousedown", "1"]);
    wait_for("the left button to go down", 5, || kinds(&fake, "mouse_button").len() == buttons + 1);
    xdo(&["windowfocus", "--sync", &other_id]);
    wait_for("the left button to be let go on the far computer", 5, || kinds(&fake, "mouse_button").len() == buttons + 2);
    assert_eq!(
        kinds(&fake, "mouse_button")[buttons..],
        [serde_json::json!({"button": "left", "state": true}), serde_json::json!({"button": "left", "state": false})]
    );
    xdo(&["mouseup", "1"]);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(kinds(&fake, "mouse_button").len(), buttons + 2, "the late release of the button must not be sent a second time");
    other.kill().ok();
    other.wait().ok();

    // Closing the window the ordinary way, with a key still held: the key is let go, the program ends
    // cleanly, and the session closes.
    window.take_keyboard();
    window.input(&["keydown", "Shift_L"]);
    wait_for("Shift down again", 5, || keys(&fake).len() == before + 3);
    python(ASK_TO_CLOSE, &[&window.id]);
    wait_for("the program to end", 10, || window.ended().is_some());
    assert_eq!(window.ended(), Some(0));
    xdo(&["keyup", "Shift_L"]);
    wait_for("the session to close", 5, || fake.seen.lock().unwrap().session_closed_at.is_some());
    assert_eq!(keys(&fake)[before + 2..], [key("ShiftLeft", true), key("ShiftLeft", false)], "Shift must be let go when the window closes");
    let mut down: Vec<String> = Vec::new();
    for (name, state) in keys(&fake) {
        if state {
            down.push(name);
        } else {
            down.retain(|k| *k != name);
        }
    }
    assert!(down.is_empty(), "left down on the far computer: {down:?}");
}

/// The picture's part of the window: width and height.
fn size(window: &Window) -> (i32, i32) {
    let (_, _, w, h) = window.place();
    (w, h)
}

/// Ctrl+Alt+0 was pressed in the window: Ctrl and Alt reached the far computer, down then up, and the 0 never did.
fn assert_only_ctrl_and_alt_went(fake: &Fake) {
    wait_for("Ctrl and Alt to be let go", 5, || keys(fake).len() >= 4);
    std::thread::sleep(Duration::from_millis(300));
    let sent = keys(fake);
    assert!(!sent.iter().any(|(name, _)| name == "Digit0"), "the 0 of Ctrl+Alt+0 is the window's, not the far computer's: {sent:?}");
    assert_eq!(sent.len(), 4, "only Ctrl and Alt, down and up: {sent:?}");
    assert_eq!(sent[..2], [key("ControlLeft", true), key("AltLeft", true)], "{sent:?}");
    let mut ups = sent[2..].to_vec();
    ups.sort();
    assert_eq!(ups, [key("AltLeft", false), key("ControlLeft", false)], "{sent:?}");
}

#[test]
#[ignore = "makes real key presses: run it with e2e/view-test.sh"]
fn a_far_screen_larger_than_the_window_gets_a_window_its_own_size_and_ctrl_alt_0_brings_it_back() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    // Larger than the window as it opens (1280x720), and it fits on this hidden screen (1600x900).
    *fake.picture_size.lock().unwrap() = (1400, 788);
    sign_in(&fake, &dir);
    let window = Window::open(&fake, &dir);
    wait_for("the window to grow to the far screen's own size", 5, || size(&window) == (1400, 788));
    assert!(window.title().contains("1400x788"), "the picture should be the far screen's, at its size: {}", window.title());
    assert_picture(&window);

    // Made smaller by hand, it stays so: the window grows by itself once only, at the first picture.
    xdo(&["windowsize", &window.id, "700", &(394 + STRIP).to_string()]);
    wait_for("the window to take the size it was given", 5, || size(&window) == (700, 394));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(size(&window), (700, 394), "a size chosen by hand must stay");

    // Ctrl+Alt+0 brings it back to the far screen's own size.
    window.input(&["key", "ctrl+alt+0"]);
    wait_for("Ctrl+Alt+0 to bring the window back to the far screen's own size", 5, || size(&window) == (1400, 788));
    assert_only_ctrl_and_alt_went(&fake);
    assert_picture(&window);
}

/// The colour on the screen at a place inside the window.
fn dot(window: &Window, x: i32, y: i32) -> String {
    let (left, top, _, _) = window.place();
    let script = "import sys\nfrom PIL import ImageGrab\nx, y = map(int, sys.argv[1:])\nprint(*ImageGrab.grab(bbox=(x, y, x + 1, y + 1)).getpixel((0, 0))[:3])";
    python(script, &[&(left + x).to_string(), &(top + y).to_string()]).trim().to_string()
}

#[test]
#[ignore = "needs a private screen: run it with e2e/view-test.sh"]
fn a_picture_that_did_not_change_is_not_drawn_again_and_one_that_did_or_was_uncovered_is() {
    const RED: &str = "255 0 0";
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let window = Window::open(&fake, &dir);
    let (_, _, w, h) = window.place();
    let (x, y) = (w / 2 - 10, h / 2 - 10);
    let daub = |how: &str| python(DAUB, &[&window.id, &x.to_string(), &y.to_string(), how]);
    let red = || dot(&window, x + 10, y + 10) == RED;
    // The encoder may go on sharpening a still picture for a moment. Once it has settled, paint stays.
    wait_for("paint on a still picture to stay for a second", 20, || {
        daub("paint");
        std::thread::sleep(Duration::from_secs(1));
        red()
    });

    // Pictures go on coming all the while, and the title goes on counting them.
    let sent = fake.seen.lock().unwrap().video_frames_sent;
    std::thread::sleep(Duration::from_millis(2500));
    assert!(red(), "a picture the same as the last one was drawn again");
    let came = fake.seen.lock().unwrap().video_frames_sent - sent;
    assert!(came > 20, "the stand-in should have gone on sending pictures, it sent {came}");
    let title = window.title();
    let rate: u32 = title.split(" pictures a second").next().and_then(|t| t.rsplit(' ').next()).and_then(|n| n.parse().ok()).unwrap();
    assert!(rate >= 8, "unchanged pictures must still be counted: {title}");

    // Uncovered, the window draws the picture it has.
    daub("uncover");
    wait_for("the uncovered window to be drawn again", 5, || !red());
    assert_picture(&window);

    // A changed picture is drawn: a terminal opens on the far screen, a black box in its middle.
    daub("paint");
    assert!(red());
    fake.desktop.terminal_open.store(true, std::sync::atomic::Ordering::SeqCst);
    wait_for("the changed picture to be drawn", 5, || dot(&window, x + 10, y + 10).split(' ').all(|part| part.parse::<i32>().unwrap() < 40));
}

#[test]
#[ignore = "makes real key presses: run it with e2e/view-test.sh"]
fn a_far_screen_smaller_than_the_window_leaves_it_as_it_is_and_ctrl_alt_0_gives_it_the_far_screens_size() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let window = Window::open(&fake, &dir);
    // The stand-in's far screen is 320x180: shown larger, in the window as it opens.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(size(&window), (1280, 720), "the window must not shrink by itself to a small far screen");

    window.input(&["key", "ctrl+alt+0"]);
    wait_for("Ctrl+Alt+0 to make the window the far screen's own size", 5, || size(&window) == (PICTURE_SIZE.0 as i32, PICTURE_SIZE.1 as i32));
    assert_only_ctrl_and_alt_went(&fake);
    assert_picture(&window);
}

#[test]
#[ignore = "makes real key presses: run it with e2e/view-test.sh"]
fn stopping_the_window_from_outside_lets_go_of_a_held_key() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let mut window = Window::open(&fake, &dir);
    window.input(&["keydown", "Shift_L"]);
    wait_for("Shift down", 5, || keys(&fake) == vec![key("ShiftLeft", true)]);
    assert!(Command::new("kill").args(["-INT", &window.child.id().to_string()]).status().unwrap().success());
    wait_for("the program to end", 10, || window.ended().is_some());
    assert_eq!(window.ended(), Some(130));
    assert_eq!(keys(&fake), vec![key("ShiftLeft", true), key("ShiftLeft", false)], "Shift must be let go before the program ends");
    wait_for("the session to close", 5, || fake.seen.lock().unwrap().session_closed_at.is_some());
}

#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn a_sign_in_that_ran_out_ends_the_window_with_a_plain_message() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let mut window = Window::open(&fake, &dir);
    fake.token_good.store(false, std::sync::atomic::Ordering::SeqCst);
    wait_for("the program to end", 10, || window.ended().is_some());
    assert_eq!(window.ended(), Some(1));
    let mut said = String::new();
    std::io::Read::read_to_string(window.child.stderr.as_mut().unwrap(), &mut said).unwrap();
    assert!(said.contains("the sign-in has run out") && said.contains("kvmdeck login"), "{said}");
}

// A Comet ends a sign-in 12 hours after it was made unless it hears "still here" with less than 6 left; an
// open window says it every 10 minutes. Here the sign-in lasts 5 seconds and the window says it every 300 ms.
#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn an_open_window_keeps_its_sign_in_from_running_out() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    let lasts = Duration::from_secs(5);
    *fake.sign_in_lasts.lock().unwrap() = Some(lasts);
    sign_in(&fake, &dir);
    let signed_at = Instant::now();
    std::env::set_var("KVMDECK_STILL_HERE_MS", "300");
    let window = Window::open(&fake, &dir);
    std::env::remove_var("KVMDECK_STILL_HERE_MS");
    std::thread::sleep((signed_at + lasts + Duration::from_secs(1)).saturating_duration_since(Instant::now()));
    let (code, said) = kvmdeck(&dir, &["check", &fake.host()], None);
    assert_eq!(code, 0, "the sign-in ran out while the window was open: {said}");
    assert!(keys(&fake).is_empty(), "saying the sign-in is in use must press no key");
    drop(window);
}

#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn a_kvm_with_no_live_picture_is_asked_for_stills_instead() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    fake.video.store(false, std::sync::atomic::Ordering::SeqCst);
    fake.live.store(false, std::sync::atomic::Ordering::SeqCst);
    sign_in(&fake, &dir);
    let window = Window::open(&fake, &dir);
    assert!(window.title().contains(", stills"), "with no live picture the title should say stills: {}", window.title());
    wait_for("a few stills", 5, || fake.seen.lock().unwrap().pictures_served >= 3);
    {
        let seen = fake.seen.lock().unwrap();
        assert_eq!((seen.live_pictures_sent, seen.video_frames_sent), (0, 0), "a KVM with neither must not have sent either");
    }
    assert_picture(&window);
    // and the keyboard works all the same
    window.input(&["key", "a"]);
    wait_for("KeyA down and up", 5, || keys(&fake) == vec![key("KeyA", true), key("KeyA", false)]);
}

#[test]
#[ignore = "makes real key presses: run it with e2e/view-test.sh"]
fn a_dropped_connection_comes_back_by_itself_and_nothing_stale_is_sent() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let window = Window::open(&fake, &dir);
    window.input(&["key", "a"]);
    window.input(&["keydown", "Shift_L"]);
    wait_for("KeyA, then Shift down", 5, || keys(&fake) == vec![key("KeyA", true), key("KeyA", false), key("ShiftLeft", true)]);
    let pictures_before = fake.seen.lock().unwrap().video_frames_sent;

    // The network drops: every connection goes, with no goodbye, and for a while the KVM lets nobody back in.
    // Shift is still down here.
    fake.letting_in.store(false, std::sync::atomic::Ordering::SeqCst);
    fake.cut_connections();
    wait_for("the window to say the connection is lost", 10, || window.title().contains("connection lost, trying again"));
    // What is typed while there is no connection is gone. It must not turn up later.
    window.input(&["key", "x"]);
    std::thread::sleep(Duration::from_millis(300));
    fake.letting_in.store(true, std::sync::atomic::Ordering::SeqCst);
    wait_for("a new session", 10, || fake.seen.lock().unwrap().sessions_opened == 2);
    wait_for("the window to say it is back", 10, || window.title().contains("go to the far computer"));
    wait_for("the video to come back", 10, || fake.seen.lock().unwrap().video_frames_sent > pictures_before + 5);

    // The real server let go of Shift when the old session ended. Its release here is old news: not sent.
    window.input(&["keyup", "Shift_L"]);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(keys(&fake).len(), 3, "nothing from before or during the drop may be sent on the new session: {:?}", &keys(&fake)[3..]);

    // And the new session carries keys as before.
    window.input(&["key", "b"]);
    wait_for("KeyB on the new session", 5, || keys(&fake).len() == 5);
    assert_eq!(keys(&fake)[3..], [key("KeyB", true), key("KeyB", false)]);
    assert_picture(&window);
}

/// A second private screen stands in for the far computer's desktop. Its clipboard is a different one.
struct FarDesktop {
    display: String,
    key: String,
}

impl FarDesktop {
    fn find() -> FarDesktop {
        let need = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set: run this with `bash e2e/view-test.sh`"));
        FarDesktop { display: need("KVMDECK_FAR_DISPLAY"), key: need("KVMDECK_FAR_XAUTHORITY") }
    }

    /// The command that starts the clipboard helper "over there".
    fn helper(&self) -> String {
        format!("env DISPLAY={} XAUTHORITY={} {} clip-agent", self.display, self.key, env!("CARGO_BIN_EXE_kvmdeck"))
    }

    fn xclip(&self) -> Command {
        let mut xclip = Command::new("xclip");
        xclip.args(["-selection", "clipboard"]).env("DISPLAY", &self.display).env("XAUTHORITY", &self.key);
        xclip
    }
}

/// Copy text on a desktop (the far one, or with None this one), as a person would with Ctrl+C.
fn copy(far: Option<&FarDesktop>, text: &str) {
    let mut xclip = match far {
        Some(far) => far.xclip(),
        None => {
            let mut xclip = Command::new("xclip");
            xclip.args(["-selection", "clipboard"]);
            xclip
        }
    };
    let mut child = xclip.arg("-i").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("xclip is needed for this test");
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), text.as_bytes()).unwrap();
    drop(child.stdin.take());
    child.wait().unwrap(); // xclip leaves a copy of itself behind to hold the text
}

/// What a paste on a desktop would give right now.
fn clipboard(far: Option<&FarDesktop>) -> String {
    let mut xclip = match far {
        Some(far) => far.xclip(),
        None => {
            let mut xclip = Command::new("xclip");
            xclip.args(["-selection", "clipboard"]);
            xclip
        }
    };
    String::from_utf8_lossy(&xclip.arg("-o").output().unwrap().stdout).to_string()
}

#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn the_clipboard_is_shared_both_ways_like_a_virtual_machines() {
    let (fake, dir, far) = (Fake::start(Mode::Normal), settings(), FarDesktop::find());
    sign_in(&fake, &dir);
    copy(None, "copied here before the window opened");
    copy(Some(&far), "something old on the far computer");

    let mut window = Window::open_with(&fake, &dir, &["--clipboard-command", &far.helper()]);
    wait_for("the title to say the clipboard is shared", 10, || window.title().contains("clipboard shared"));

    // What was copied here before can be pasted there. The far computer's old text does not come back.
    wait_for("this computer's text on the far clipboard", 10, || clipboard(Some(&far)) == "copied here before the window opened");
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(clipboard(None), "copied here before the window opened");

    // Copy there, paste here. Any text goes, not only what a US keyboard can type.
    let fancy = "from the far computer: na\u{ef}ve \u{2713} \u{65e5}\u{672c}\n\tsecond line";
    copy(Some(&far), fancy);
    wait_for("the far computer's text on this clipboard", 10, || clipboard(None) == fancy);

    // Copy here, paste there.
    copy(None, "and back again");
    wait_for("this computer's new text on the far clipboard", 10, || clipboard(Some(&far)) == "and back again");

    // Nothing of this is typed: no key reaches the far computer.
    assert!(keys(&fake).is_empty(), "sharing the clipboard must not press keys: {:?}", keys(&fake));

    // Closing the window ends the helper too.
    python(ASK_TO_CLOSE, &[&window.id]);
    wait_for("the program to end", 10, || window.ended().is_some());
    assert_eq!(window.ended(), Some(0));
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        // Only a process that IS the helper counts: its whole command line is "…/kvmdeck clip-agent".
        let left = Command::new("pgrep").args(["-af", r"^\S*kvmdeck clip-agent$"]).output().unwrap();
        if !left.status.success() {
            break;
        }
        assert!(Instant::now() < until, "the helper is still running after the window closed:\n{}", String::from_utf8_lossy(&left.stdout));
        std::thread::sleep(Duration::from_millis(100));
    }

    // The setting is remembered: the next window shares again with nothing asked.
    let again = Window::open(&fake, &dir);
    wait_for("the next window to share the clipboard by itself", 10, || again.title().contains("clipboard shared"));
    copy(None, "second window");
    wait_for("sharing in the second window", 10, || clipboard(Some(&far)) == "second window");
    drop(again);

    // And it can be switched off again.
    let off = Window::open_with(&fake, &dir, &["--no-clipboard"]);
    std::thread::sleep(Duration::from_millis(800));
    assert!(!off.title().contains("clipboard"), "after --no-clipboard the title should not speak of it: {}", off.title());
    copy(None, "not shared any more");
    std::thread::sleep(Duration::from_millis(800));
    assert_ne!(clipboard(Some(&far)), "not shared any more");
}

/// A real click on the strip's box, Share copy and paste.
fn click_the_box(window: &Window) {
    let (_, _, _, h) = window.place();
    window.point(16, h + STRIP / 2);
    window.input(&["click", "1"]);
}

/// The strip's own picture, as bytes. Keeps it too, to look at after.
fn strip(window: &Window, name: &str) -> String {
    let (x, y, w, h) = window.place();
    let kept = format!("{}/strip-{name}.png", env!("CARGO_TARGET_TMPDIR"));
    let script = "import sys, hashlib\nfrom PIL import ImageGrab\nx, y, w, h = map(int, sys.argv[1:5])\n\
                  p = ImageGrab.grab(bbox=(x, y, x + w, y + h))\np.save(sys.argv[5])\nprint(hashlib.sha256(p.tobytes()).hexdigest())";
    python(script, &[&x.to_string(), &(y + h).to_string(), &w.to_string(), &STRIP.to_string(), &kept])
}

#[test]
#[ignore = "makes real mouse clicks: run it with e2e/view-test.sh"]
fn the_box_under_the_picture_switches_the_shared_clipboard_off_and_on_and_is_remembered() {
    let (fake, dir, far) = (Fake::start(Mode::Normal), settings(), FarDesktop::find());
    sign_in(&fake, &dir);
    copy(Some(&far), "old text over there");
    copy(None, "before");
    let window = Window::open_with(&fake, &dir, &["--clipboard-command", &far.helper()]);
    wait_for("the clipboard to be shared", 10, || window.title().contains("clipboard shared") && clipboard(Some(&far)) == "before");
    window.point(600, 300);
    std::thread::sleep(Duration::from_millis(300));
    let on = strip(&window, "on");

    // Unticked, nothing goes across, either way.
    click_the_box(&window);
    wait_for("the title to stop speaking of the clipboard", 5, || !window.title().contains("clipboard"));
    copy(None, "only here");
    copy(Some(&far), "only there");
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!((clipboard(None).as_str(), clipboard(Some(&far)).as_str()), ("only here", "only there"));
    window.point(600, 300);
    std::thread::sleep(Duration::from_millis(300));
    assert_ne!(strip(&window, "off"), on, "the box shows that it is not ticked");
    drop(window);

    // The next window stays that way, and a tick is all it takes to share again: the far computer is still known.
    let window = Window::open(&fake, &dir);
    std::thread::sleep(Duration::from_millis(1000));
    assert!(!window.title().contains("clipboard"), "switched off is remembered: {}", window.title());
    assert_eq!(clipboard(Some(&far)), "only there");
    click_the_box(&window);
    wait_for("the clipboard to be shared again", 10, || window.title().contains("clipboard shared") && clipboard(Some(&far)) == "only here");
    copy(Some(&far), "from there again");
    wait_for("the far computer's text on this clipboard", 10, || clipboard(None) == "from there again");
    drop(window);
    let window = Window::open(&fake, &dir);
    wait_for("the next window to share by itself", 10, || window.title().contains("clipboard shared"));

    // The clicks were this window's own: no button and no key reached the far computer.
    assert_eq!(kinds(&fake, "mouse_button"), Vec::<serde_json::Value>::new());
    assert!(keys(&fake).is_empty(), "{:?}", keys(&fake));
}

#[test]
#[ignore = "makes real mouse clicks: run it with e2e/view-test.sh"]
fn a_tick_with_no_far_computer_set_up_says_how_to_and_the_window_goes_on() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let window = Window::open(&fake, &dir);
    let (_, _, _, h) = window.place();
    window.point(16, h + STRIP / 2);
    std::thread::sleep(Duration::from_millis(300));
    let before = strip(&window, "not-asked");
    window.input(&["click", "1"]);
    wait_for("the strip to say how to set it up", 5, || strip(&window, "not-set-up") != before);
    window.input(&["key", "a"]);
    wait_for("KeyA down and up", 5, || keys(&fake) == vec![key("KeyA", true), key("KeyA", false)]);
    assert_eq!(kinds(&fake, "mouse_button"), Vec::<serde_json::Value>::new());
}

#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn a_far_computer_that_is_not_there_at_first_is_tried_again() {
    let (fake, dir, far) = (Fake::start(Mode::Normal), settings(), FarDesktop::find());
    sign_in(&fake, &dir);
    copy(None, "waiting to go across");
    let awake = dir.join("awake");
    let command = format!("test -e {} || {{ echo 'no route to it' >&2; exit 3; }}; exec {}", awake.display(), far.helper());
    let window = Window::open_with(&fake, &dir, &["--clipboard-command", &command]);
    wait_for("the title to say why", 10, || window.title().contains("clipboard not shared: no route to it"));
    strip(&window, "failed");
    std::fs::write(&awake, "").unwrap();
    wait_for("the clipboard to be shared with nothing asked", 15, || {
        window.title().contains("clipboard shared") && clipboard(Some(&far)) == "waiting to go across"
    });
}

#[test]
#[ignore = "makes real key presses: run it with e2e/view-test.sh"]
fn a_clipboard_helper_that_cannot_start_does_not_stop_the_window() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let window = Window::open_with(&fake, &dir, &["--clipboard-command", "echo 'no such computer' >&2; exit 3"]);
    wait_for("the title to say why the clipboard is not shared", 10, || window.title().contains("clipboard not shared: no such computer"));
    window.input(&["key", "a"]);
    wait_for("KeyA down and up", 5, || keys(&fake) == vec![key("KeyA", true), key("KeyA", false)]);
}

#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn a_kvm_with_no_video_route_shows_its_run_of_jpegs() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    fake.video.store(false, std::sync::atomic::Ordering::SeqCst);
    sign_in(&fake, &dir);
    let window = Window::open(&fake, &dir);
    wait_for("the title to say the picture is the JPEG run", 10, || window.title().contains(", live JPEG, "));
    // The run of JPEGs is heavy enough to show up in the title's count of megabits a second.
    // (The stand-in's H.264 of a screen that never changes is only a few bytes a frame.)
    wait_for("the title to say how much data the picture takes", 5, || megabits(&window.title()) > 0.0);
    assert!(window.title().contains("(no H.264: "), "the title should say why the better way is not in use: {}", window.title());
    assert_picture(&window);
    let seen = fake.seen.lock().unwrap();
    assert!(seen.live_pictures_sent > 0);
    assert_eq!((seen.video_frames_sent, seen.pictures_served), (0, 0));
}

#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn a_video_route_that_connects_and_stays_silent_is_given_up_on_and_the_window_says_why() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    fake.video_stuck.store(true, std::sync::atomic::Ordering::SeqCst);
    sign_in(&fake, &dir);
    let opened = Instant::now();
    let window = Window::open(&fake, &dir); // returns once the title counts pictures a second
    assert!(opened.elapsed() < Duration::from_secs(16), "a silent video route held the window up for {:?}", opened.elapsed());
    wait_for("the title to say the picture is the JPEG run", 5, || window.title().contains(", live JPEG, "));
    assert!(
        window.title().contains("(no H.264: the KVM's H.264 route sent 0 frames in 10 seconds and none became a picture: no frames came)"),
        "the title should say what was seen on the silent route: {}",
        window.title()
    );
    assert_picture(&window);
}

#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn the_picture_can_be_held_to_a_plainer_way_by_hand() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let window = Window::open_with(&fake, &dir, &["--picture", "stills"]);
    assert!(window.title().contains(", stills, "), "{}", window.title());
    assert_picture(&window);
    {
        let seen = fake.seen.lock().unwrap();
        assert_eq!((seen.video_frames_sent, seen.live_pictures_sent), (0, 0), "asked for stills: nothing better should be tried");
    }
    drop(window);
    let window = Window::open_with(&fake, &dir, &["--picture", "jpeg"]);
    wait_for("the JPEG run when asked for", 10, || window.title().contains(", live JPEG, "));
    assert_eq!(fake.seen.lock().unwrap().video_frames_sent, 0);
}

#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn video_that_comes_without_its_header_is_started_afresh_and_then_shows() {
    // What a real Comet did: frames came, and the decoder could begin none of them.
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    fake.headerless.store(true, std::sync::atomic::Ordering::SeqCst);
    sign_in(&fake, &dir);
    let window = Window::open(&fake, &dir);
    wait_for("H.264 video after the fresh start", 20, || window.title().contains(", live H.264, "));
    assert_picture(&window);
    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen.video_restarts, 1, "the KVM's video should have been started afresh once, and only once");
    assert_eq!((seen.live_pictures_sent, seen.pictures_served), (0, 0), "no lesser way should have been needed");
}

#[test]
#[ignore = "makes real key presses: run it with e2e/view-test.sh"]
fn a_far_computer_that_sends_no_picture_is_said_so_and_a_key_pressed_in_the_window_wakes_it() {
    // What a real Comet did with the far screen asleep: every way of getting the picture was up, and none had
    // one to give. The window stayed blank and gave no reason.
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    fake.signal.store(false, std::sync::atomic::Ordering::SeqCst);
    fake.wakes_on_input.store(true, std::sync::atomic::Ordering::SeqCst);
    sign_in(&fake, &dir);
    let mut window = Window::start(&fake, &dir, &[]);
    // Said soon: well before any way of getting the picture would have been given up on.
    wait_for("the title to say the far computer sends no picture", 8, || window.title().contains(NO_PICTURE));
    assert!(window.title().contains("A key pressed here may wake it"), "the title should say what can be done: {}", window.title());
    assert!(is_dark(&window), "with no picture the window should be dark");
    assert!(fake.seen.lock().unwrap().all.is_empty(), "nothing may be pressed or moved on the far computer to find this out");

    // The person at the window presses Shift; the far screen wakes; the picture comes, by the best way.
    window.take_keyboard();
    assert!(window.title().contains(NO_PICTURE), "still no picture, and nothing sent yet: {}", window.title());
    window.input(&["key", "Shift_L"]);
    wait_for("the far computer's picture, as H.264 video", 15, || window.title().contains(", live H.264, "));
    assert_picture(&window);
    assert_eq!(keys(&fake), vec![key("ShiftLeft", true), key("ShiftLeft", false)], "only the key the person pressed");
    assert!(!window.title().contains("(no "), "no way of getting the picture should have been given up on: {}", window.title());
    {
        let seen = fake.seen.lock().unwrap();
        assert_eq!((seen.live_pictures_sent, seen.pictures_served), (0, 0), "no lesser way should have been fallen back to while there was no picture");
    }

    // And it was said in the terminal too, both ways.
    python(ASK_TO_CLOSE, &[&window.id]);
    wait_for("the program to end", 10, || window.ended().is_some());
    let mut said = String::new();
    std::io::Read::read_to_string(window.child.stderr.as_mut().unwrap(), &mut said).unwrap();
    assert!(said.contains(&format!("kvmdeck: {NO_PICTURE}")) && said.contains("the far computer sends a picture again"), "{said}");
}

#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn a_far_computer_that_stops_sending_part_way_is_said_so_and_its_picture_comes_back_by_itself() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let window = Window::open(&fake, &dir);
    assert!(window.title().contains(", live H.264, "), "{}", window.title());
    assert_picture(&window);

    // The far computer's screen goes to sleep, or it is switched off.
    fake.signal.store(false, std::sync::atomic::Ordering::SeqCst);
    wait_for("the title to say the far computer sends no picture", 8, || window.title().contains(NO_PICTURE));
    // Its last picture must not stay up as if it were still its screen.
    wait_for("the window to go dark", 5, || is_dark(&window));

    // It comes back (someone woke it, or it has started again): so does the picture, by the same way as before.
    fake.signal.store(true, std::sync::atomic::Ordering::SeqCst);
    wait_for("the far computer's picture, as H.264 video again", 15, || window.title().contains(", live H.264, "));
    assert_picture(&window);
    assert!(!window.title().contains("(no "), "no way of getting the picture should have been given up on: {}", window.title());
    assert!(keys(&fake).is_empty(), "no key may be pressed on the far computer to find out or to wake it: {:?}", keys(&fake));
    let seen = fake.seen.lock().unwrap();
    assert_eq!((seen.live_pictures_sent, seen.pictures_served), (0, 0), "no lesser way should have been fallen back to");
}

#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn the_plainer_ways_of_getting_the_picture_say_it_too_and_wait_for_the_far_computer() {
    for (way, shown) in [("jpeg", ", live JPEG, "), ("stills", ", stills, ")] {
        let (fake, dir) = (Fake::start(Mode::Normal), settings());
        fake.signal.store(false, std::sync::atomic::Ordering::SeqCst);
        // Only a KVM's standard video program says what comes in from the far computer, and only it gives JPEGs
        // and stills. Both ways switch a Comet to it from its own video, as it starts out.
        sign_in(&fake, &dir);
        let window = Window::start(&fake, &dir, &["--picture", way]);
        wait_for("the title to say the far computer sends no picture", 8, || window.title().contains(NO_PICTURE));
        assert!(is_dark(&window), "with no picture the window should be dark ({way})");
        fake.signal.store(true, std::sync::atomic::Ordering::SeqCst);
        wait_for("the far computer's picture, the way asked for", 15, || window.title().contains(shown));
        assert_picture(&window);
        assert!(!window.title().contains("(no "), "the way asked for should not have been given up on ({way}): {}", window.title());
    }

    // A Comet showing its own video has no stills at all: its video program is off (read in its server code;
    // seen on a real one 2026-12-16). Held to stills, the window switches it before the first one, and can
    // then say what comes in from the far computer, not only that the KVM has no picture.
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    fake.signal.store(false, std::sync::atomic::Ordering::SeqCst);
    sign_in(&fake, &dir);
    let window = Window::start(&fake, &dir, &["--picture", "stills"]);
    wait_for("the title to say the far computer sends no picture", 8, || window.title().contains(NO_PICTURE));
    assert!(!window.title().contains("the KVM has no picture right now"), "{}", window.title());
    assert_eq!(fake.seen.lock().unwrap().params_set.first().map(String::as_str), Some("gl_webrtc=false"), "the switch should come first");
    fake.signal.store(true, std::sync::atomic::Ordering::SeqCst);
    wait_for("stills, once there is a picture", 15, || window.title().contains(", stills, "));
    assert_picture(&window);
}

#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn video_marked_as_a_comets_plays_steadily() {
    // On a real Comet the picture came at two a second with "the KVM's video cannot be read" flickering in the
    // title: the decoder gave out on the fifth frame after every key frame. Its video is High profile with
    // its pictures numbered in twos; the stand-in's own is Baseline, which never showed it.
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    fake.comet_video.store(true, std::sync::atomic::Ordering::SeqCst);
    sign_in(&fake, &dir);
    let window = Window::open(&fake, &dir);
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(4) {
        let title = window.title();
        assert!(title.contains(", live H.264, ") && !title.contains("no picture"), "the picture should stay up, as H.264 video: {title}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_picture(&window);
    let title = window.title();
    let a_second: u32 = title.split(" pictures a second").next().and_then(|before| before.rsplit(' ').next()).and_then(|n| n.parse().ok()).unwrap_or(0);
    assert!(a_second >= 15, "the stand-in sends 30 frames a second, and nearly all should show: {title}");
    assert!(!title.contains("(no "), "no way of getting the picture should have been given up on: {title}");
    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen.key_frames_asked, 0, "the decoder should never have lost its place and needed a key frame");
}

/// The short title: "kvmdeck: HOST  |  N pictures a second", then `rest`. Gives N.
fn short_title(title: &str, host: &str, rest: &str) -> Option<u32> {
    title.strip_prefix(&format!("kvmdeck: {host}  |  "))?.strip_suffix(rest)?.strip_suffix(" pictures a second")?.parse().ok()
}

#[test]
#[ignore = "makes real key presses and mouse clicks: run it with e2e/view-test.sh"]
fn with_no_option_the_title_is_short_when_all_is_well_and_says_what_is_not() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let window = Window::launch(&fake, &dir, &[]);
    let host = fake.host();

    // The keyboard is not here yet, and that is not as it should be: the title says so, and nothing more.
    wait_for("the short title, saying the keyboard is elsewhere", 15, || {
        short_title(&window.title(), &host, "  |  click here to use the far computer").is_some_and(|rate| rate > 0)
    });

    // With the keyboard here all is well: the KVM's name and the pictures a second, and that is the whole title.
    xdo(&["windowfocus", "--sync", &window.id]);
    wait_for("the short title, with nothing more to say", 5, || xdo(&["getwindowfocus"]) == window.id && short_title(&window.title(), &host, "").is_some());
    let title = window.title();
    assert!(short_title(&title, &host, "").is_some_and(|rate| rate > 0), "the picture should be coming: {title}");
    for left_out in ["Mbit/s", "live H.264", "800x600", "go to the far computer", "clipboard"] {
        assert!(!title.contains(left_out), "the short title should leave out {left_out:?}: {title}");
    }

    // It is the same window underneath: a key pressed in it reaches the far computer.
    let before = keys(&fake).len();
    window.input(&["key", "a"]);
    wait_for("the key to reach the far computer", 5, || keys(&fake).len() == before + 2);
    assert_eq!(keys(&fake)[before..], [key("KeyA", true), key("KeyA", false)]);
}

#[test]
#[ignore = "opens a window: run it with e2e/view-test.sh"]
fn the_window_carries_its_icon_and_its_name_and_the_desktop_entry_is_put_in_place_once() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let share = dir.join("share");
    let (entry, icon) = (share.join("applications/kvmdeck.desktop"), share.join("icons/hicolor/256x256/apps/kvmdeck.png"));
    let said_on_ending = |window: &mut Window| {
        window.child.kill().unwrap();
        window.child.wait().unwrap();
        let mut said = String::new();
        std::io::Read::read_to_string(window.child.stderr.as_mut().unwrap(), &mut said).unwrap();
        said
    };

    let mut window = Window::open(&fake, &dir);
    let property = |window: &Window, args: &[&str]| {
        let out = Command::new("xprop").args(["-id", &window.id]).args(args).output().expect("xprop is needed for this test");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    // The name a desktop matches the entry by.
    assert_eq!(property(&window, &["WM_CLASS"]), r#"WM_CLASS(STRING) = "kvmdeck", "kvmdeck""#);
    // The icon the window itself carries: the first two numbers of it are its width and height (xprop counts
    // eight bytes a number here, so sixteen bytes is those two).
    assert_eq!(property(&window, &["-len", "16", "32c", "_NET_WM_ICON"]), "_NET_WM_ICON(CARDINAL) = 256, 256");

    // The entry, for the desktops that do not look at the window's own icon, and the picture it names.
    assert_eq!(std::fs::read(&icon).unwrap(), include_bytes!("../assets/icon-256.png"));
    let text = std::fs::read_to_string(&entry).unwrap();
    for line in ["[Desktop Entry]", "Name=kvmdeck", "StartupWMClass=kvmdeck", "NoDisplay=true", &format!("Icon={}", icon.display())] {
        assert!(text.lines().any(|l| l == line), "the entry should have the line {line:?}: {text}");
    }
    let said = said_on_ending(&mut window);
    assert!(said.contains(&format!("kvmdeck: put its icon where a desktop looks for one: {} and {}", entry.display(), icon.display())), "{said}");
    drop(window);

    // The next window finds them there: it writes nothing and says nothing about it.
    let written = std::fs::metadata(&entry).unwrap().modified().unwrap();
    let mut window = Window::open(&fake, &dir);
    assert_eq!(property(&window, &["-len", "16", "32c", "_NET_WM_ICON"]), "_NET_WM_ICON(CARDINAL) = 256, 256");
    let said = said_on_ending(&mut window);
    assert!(!said.contains("icon"), "the second window should have nothing to say about the icon: {said}");
    assert_eq!(std::fs::metadata(&entry).unwrap().modified().unwrap(), written, "the entry should not have been written again");
}
