//! The shared clipboard: text copied on one computer can be pasted on the other, as with a virtual machine.
//!
//! A KVM carries only picture, keys and mouse, so this needs a helper on the far computer, the way a virtual
//! machine needs its guest tools. The helper is `kvmdeck clip-agent`. The window starts it there (over ssh, or
//! by a command you give) and talks to it over that one pipe. Each end watches its own clipboard and tells
//! the other when the text changes. Text only.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The helper's first line, so the window knows it reached the helper and not something else.
const HELLO: &str = "kvmdeck-clip 1";
/// The largest text passed on. A clipboard can hold far more; that stays where it is.
const LARGEST: usize = 1 << 20;
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// A clipboard, as far as sharing needs one. (Tests use a stand-in.)
pub trait Board: Send + 'static {
    /// The text it holds, if it holds text.
    fn text(&mut self) -> Option<String>;
    fn put(&mut self, text: &str);
}

struct Desktop(arboard::Clipboard);

impl Board for Desktop {
    fn text(&mut self) -> Option<String> {
        self.0.get_text().ok()
    }
    fn put(&mut self, text: &str) {
        self.0.set_text(text.to_string()).ok();
    }
}

fn desktop() -> Result<Desktop, String> {
    arboard::Clipboard::new().map(Desktop).map_err(|e| format!("cannot reach the clipboard: {e}"))
}

/// One text on the pipe: four bytes saying how long it is, then the text.
fn send(to: &mut impl Write, text: &str) -> std::io::Result<()> {
    to.write_all(&(text.len() as u32).to_be_bytes())?;
    to.write_all(text.as_bytes())?;
    to.flush()
}

fn receive(from: &mut impl Read) -> Result<String, String> {
    let mut length = [0u8; 4];
    from.read_exact(&mut length).map_err(|e| format!("the other end went away: {e}"))?;
    let length = u32::from_be_bytes(length) as usize;
    if length > LARGEST {
        return Err(format!("the other end claims a text of {length} bytes"));
    }
    let mut text = vec![0; length];
    from.read_exact(&mut text).map_err(|e| format!("the other end went away part-way: {e}"))?;
    String::from_utf8(text).map_err(|_| "the other end sent something that is not text".to_string())
}

/// Keeps one clipboard in step with the other end, until the pipe closes or `stop` is set. From then on nothing
/// the other end still says is taken, and its pipe is let go, which ends the helper.
///
/// `tells_first`: this end tells the other what it holds at the start. The window's end does. The helper's
/// end does not: if both did, the two clipboards would just swap.
pub fn keep_in_step(
    board: impl Board,
    mut from: impl Read + Send + 'static,
    mut to: impl Write,
    tells_first: bool,
    look_every: Duration,
    stop: Arc<AtomicBool>,
) {
    struct State<B> {
        board: B,
        /// The text both ends agree on: the last one sent or received. It is never sent back.
        agreed: String,
    }
    let state = Arc::new(Mutex::new(State { board, agreed: String::new() }));
    if !tells_first {
        let mut state = state.lock().unwrap();
        state.agreed = state.board.text().unwrap_or_default();
    }
    let (for_reader, reader_stop) = (state.clone(), stop.clone());
    std::thread::spawn(move || {
        while let Ok(text) = receive(&mut from) {
            let mut state = for_reader.lock().unwrap();
            if reader_stop.load(Ordering::SeqCst) {
                break;
            }
            if text != state.agreed {
                state.board.put(&text);
                state.agreed = text;
            }
        }
        reader_stop.store(true, Ordering::SeqCst); // the pipe closed: nothing more to keep in step with
    });
    while !stop.load(Ordering::SeqCst) {
        let news = {
            let mut state = state.lock().unwrap();
            match state.board.text() {
                Some(text) if !text.is_empty() && text.len() <= LARGEST && text != state.agreed => {
                    state.agreed = text.clone();
                    Some(text)
                }
                _ => None,
            }
        };
        if let Some(text) = news {
            if send(&mut to, &text).is_err() {
                break;
            }
        }
        std::thread::sleep(look_every);
    }
    stop.store(true, Ordering::SeqCst);
}

/// Started over ssh there is no desktop in the environment. Point at this user's own running desktop.
fn find_desktop() {
    if std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return;
    }
    let uid = std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0);
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")));
    std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    if runtime.join("wayland-0").exists() {
        std::env::set_var("WAYLAND_DISPLAY", "wayland-0");
    }
    // The key to the X display: where the common desktops keep it.
    let mut keys = vec![runtime.join("gdm/Xauthority")];
    if let Ok(entries) = std::fs::read_dir(&runtime) {
        keys.extend(
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(".mutter-Xwaylandauth") || n.starts_with("xauth_"))),
        );
    }
    if let Some(home) = std::env::var_os("HOME") {
        keys.push(PathBuf::from(home).join(".Xauthority"));
    }
    if let Some(key) = keys.into_iter().find(|k| k.exists()) {
        std::env::set_var("XAUTHORITY", key);
    }
    for display in [":0", ":1"] {
        std::env::set_var("DISPLAY", display);
        if arboard::Clipboard::new().is_ok() {
            return;
        }
    }
}

/// The helper, run on the far computer. Talks on its standard input and output until the window goes away.
pub fn agent() -> Result<(), String> {
    find_desktop();
    let board = desktop().map_err(|why| format!("{why}. Is a desktop session running for this user on this computer?"))?;
    println!("{HELLO}");
    std::io::stdout().flush().ok();
    keep_in_step(board, std::io::stdin(), std::io::stdout(), false, LOOK_EVERY, Arc::new(AtomicBool::new(false)));
    Ok(())
}

/// A plain ssh address and nothing else: it ends up on a command line.
pub fn ssh_address(target: &str) -> Result<&str, String> {
    if target.is_empty() || target.starts_with('-') || !target.chars().all(|c| c.is_ascii_alphanumeric() || "@._:-".contains(c)) {
        return Err(format!("{target:?} does not look like an ssh address (like you@192.168.1.60)"));
    }
    Ok(target)
}

/// The command that starts the helper on the far computer over ssh. It must be signed in to without a
/// password (ssh keys), and kvmdeck must be installed there. A connection that goes quiet for half a minute
/// (the far computer asleep, or off the network) is given up, so that the window hears of it.
pub fn over_ssh(target: &str) -> Result<String, String> {
    let target = ssh_address(target)?;
    Ok(format!(
        "ssh -o BatchMode=yes -o ConnectTimeout=5 -o ServerAliveInterval=15 -o ServerAliveCountMax=2 {target} 'command -v kvmdeck >/dev/null && exec kvmdeck clip-agent; exec \"$HOME/.local/bin/kvmdeck\" clip-agent'"
    ))
}

/// The window's end of the shared clipboard. Dropping it stops the sharing and the helper.
pub struct Sharing {
    child: Child,
    /// Set when the window itself ends the sharing, so its end is not reported as a fault.
    closing: Arc<AtomicBool>,
    /// Stops this end. Ending the child is not enough: it can be a shell, and what it started lives on with the pipe.
    stop: Arc<AtomicBool>,
}

impl Drop for Sharing {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
        self.stop.store(true, Ordering::SeqCst);
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// Start the helper with `command` and share this computer's clipboard with it.
/// `tell` hears once whether it worked (Ok) or why not, and once more if the sharing stops later.
pub fn start(command: &str, tell: impl Fn(Result<(), String>) + Send + 'static) -> Result<Sharing, String> {
    let mut child = Command::new("sh")
        .args(["-c", command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start the clipboard helper: {e}"))?;
    let (to, from, mut complaints) = (child.stdin.take().unwrap(), child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let closing = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let (window_closing, stop_here) = (closing.clone(), stop.clone());
    std::thread::spawn(move || {
        let mut from = BufReader::new(from);
        let mut first = String::new();
        from.read_line(&mut first).ok();
        if window_closing.load(Ordering::SeqCst) {
            return;
        }
        if first.trim_end() != HELLO {
            // Whatever the command said on its way out is the best reason there is.
            let mut said = String::new();
            complaints.read_to_string(&mut said).ok();
            let why = said.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("the helper did not answer").to_string();
            return tell(Err(why));
        }
        match desktop() {
            Ok(board) => {
                tell(Ok(()));
                keep_in_step(board, from, to, true, LOOK_EVERY, stop_here);
                if !window_closing.load(Ordering::SeqCst) {
                    tell(Err("the helper on the far computer went away".into()));
                }
            }
            Err(why) => tell(Err(why)),
        }
    });
    Ok(Sharing { child, closing, stop })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    /// A clipboard the test can look into and change from outside.
    #[derive(Clone, Default)]
    struct Pretend(Arc<Mutex<String>>);

    impl Pretend {
        fn holding(text: &str) -> Pretend {
            Pretend(Arc::new(Mutex::new(text.to_string())))
        }
        fn now(&self) -> String {
            self.0.lock().unwrap().clone()
        }
        fn copy(&self, text: &str) {
            *self.0.lock().unwrap() = text.to_string();
        }
    }

    impl Board for Pretend {
        fn text(&mut self) -> Option<String> {
            Some(self.now())
        }
        fn put(&mut self, text: &str) {
            self.copy(text);
        }
    }

    /// Two ends joined by a pipe, as the window and the helper are. Returns their clipboards.
    fn joined(here: &str, there: &str) -> (Pretend, Pretend) {
        let (here, there, _) = joined_until(here, there);
        (here, there)
    }

    /// The same, with what stops the window's end.
    fn joined_until(here: &str, there: &str) -> (Pretend, Pretend, Arc<AtomicBool>) {
        let stop = Arc::new(AtomicBool::new(false));
        let (here, there) = (Pretend::holding(here), Pretend::holding(there));
        let (a, b) = UnixStream::pair().unwrap();
        let fast = Duration::from_millis(10);
        let (board, from, to) = (here.clone(), a.try_clone().unwrap(), a);
        let stop_here = stop.clone();
        std::thread::spawn(move || keep_in_step(board, from, to, true, fast, stop_here));
        let (board, from, to) = (there.clone(), b.try_clone().unwrap(), b);
        std::thread::spawn(move || keep_in_step(board, from, to, false, fast, Arc::new(AtomicBool::new(false))));
        (here, there, stop)
    }

    fn settle() {
        std::thread::sleep(Duration::from_millis(250));
    }

    #[test]
    fn what_is_on_this_clipboard_at_the_start_reaches_the_far_one_and_not_the_other_way() {
        let (here, there) = joined("copied here before", "old text over there");
        settle();
        assert_eq!(there.now(), "copied here before");
        assert_eq!(here.now(), "copied here before", "the far computer's old text must not come back and replace ours");
    }

    #[test]
    fn a_copy_on_either_computer_can_be_pasted_on_the_other() {
        let (here, there) = joined("", "");
        here.copy("from here");
        settle();
        assert_eq!(there.now(), "from here");
        there.copy("from there, with na\u{ef}ve \u{2713} \u{65e5}\u{672c} and\ttabs\nand lines");
        settle();
        assert_eq!(here.now(), "from there, with na\u{ef}ve \u{2713} \u{65e5}\u{672c} and\ttabs\nand lines");
        here.copy("and back again");
        settle();
        assert_eq!(there.now(), "and back again");
    }

    #[test]
    fn once_stopped_nothing_goes_across_either_way_though_the_other_end_is_still_there() {
        let (here, there, stop) = joined_until("shared", "");
        settle();
        assert_eq!(there.now(), "shared");
        stop.store(true, Ordering::SeqCst);
        there.copy("only there");
        settle();
        here.copy("only here");
        settle();
        assert_eq!((here.now().as_str(), there.now().as_str()), ("only here", "only there"));
    }

    #[test]
    fn an_emptied_clipboard_does_not_wipe_the_other_one() {
        let (here, there) = joined("keep me", "");
        settle();
        here.copy("");
        settle();
        assert_eq!(there.now(), "keep me");
    }

    #[test]
    fn texts_travel_whole_and_nonsense_is_refused() {
        let mut pipe = Vec::new();
        send(&mut pipe, "one").unwrap();
        send(&mut pipe, "tw\u{f6}\n").unwrap();
        let mut from = &pipe[..];
        assert_eq!(receive(&mut from).unwrap(), "one");
        assert_eq!(receive(&mut from).unwrap(), "tw\u{f6}\n");
        assert!(receive(&mut from).is_err(), "the end of the pipe is an end, not an empty text");
        assert!(receive(&mut &[0xff, 0xff, 0xff, 0xff, b'x'][..]).unwrap_err().contains("claims"), "a huge length is not believed");
        assert!(receive(&mut &[0, 0, 0, 2, 0xff, 0xfe][..]).unwrap_err().contains("not text"));
    }

    #[test]
    fn only_a_plain_ssh_address_is_taken() {
        assert!(over_ssh("me@192.168.1.60").unwrap().contains("me@192.168.1.60 "));
        assert!(over_ssh("farbox").is_ok());
        for bad in ["", "-oProxyCommand=x", "me@host; rm -rf ~", "me@host $(x)", "a b"] {
            assert!(over_ssh(bad).is_err(), "{bad:?} was taken as an ssh address");
        }
    }
}
