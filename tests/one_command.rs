//! `e2e/one-command.sh`, end to end: the real script, and the real `kvmdeck view` on the script's own hidden
//! screen, against the stand-in KVM, whose far desktop opens a terminal on Ctrl+Alt+T and closes it on `exit`.
//! Each key must go out only after the look before it says yes, and a stop must send nothing more.
//!
//! The script needs Xvfb, xwininfo and python3 with PIL, so these are left out of a plain `cargo test`, and
//! `e2e/view-test.sh` runs them:
//!
//!     bash e2e/view-test.sh

mod common;

use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use common::*;

/// The script, running, and what it has said so far.
struct Run {
    child: Child,
    lines: Receiver<String>,
    said: String,
}

impl Run {
    fn start(fake: &Fake, settings: &Path, command: &str) -> Run {
        let mut child = Command::new("bash")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/e2e/one-command.sh"))
            .args([fake.host().as_str(), command])
            .env("KVMDECK", env!("CARGO_BIN_EXE_kvmdeck"))
            .env("XDG_CONFIG_HOME", settings)
            // The icon and its desktop entry go under here, not into the real home of whoever runs the tests.
            .env("XDG_DATA_HOME", settings.join("share"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // A group of its own, so a test that fails part-way can stop it all: see the Drop below.
            .process_group(0)
            .spawn()
            .expect("bash is needed for this test");
        let (send, lines) = channel();
        let out = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Run { child, lines, said: String::new() }
    }

    /// The next line the script says. None once it has ended.
    fn next(&mut self) -> Option<String> {
        match self.lines.recv_timeout(Duration::from_secs(60)) {
            Ok(line) => {
                self.said += &line;
                self.said.push('\n');
                Some(line)
            }
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => panic!("the script said nothing for a minute. So far:\n{}", self.said),
        }
    }

    /// Wait for the script's next question, and answer it. Returns the question and the picture it showed.
    fn answer(&mut self, with: &str) -> (String, PathBuf) {
        let (mut question, mut picture) = (None, None);
        loop {
            let Some(line) = self.next() else { panic!("the script ended without asking. It said:\n{}", self.said) };
            if let Some(asked) = line.strip_prefix("ASK  ") {
                question = Some(asked.to_string());
            } else if let Some(path) = line.trim_start().strip_prefix("the picture: ") {
                picture = Some(PathBuf::from(path));
            } else if let Some(file) = line.trim_start().strip_prefix("answer by writing yes or no into ") {
                std::fs::write(file, with).unwrap();
                return (question.expect("a question before the answer"), picture.expect("a picture with the question"));
            }
        }
    }

    /// Let it run to the end: how it ended, and everything it said.
    fn finish(mut self) -> (i32, String) {
        while self.next().is_some() {}
        (self.child.wait().unwrap().code().unwrap_or(-1), std::mem::take(&mut self.said))
    }
}

impl Drop for Run {
    /// A test that fails part-way stops the script, with its hidden screen and its window: left alone, it would
    /// wait ten minutes for an answer, and hold the test run's output open all that time.
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            Command::new("kill").args(["-TERM", "--", &format!("-{}", self.child.id())]).status().ok();
            self.child.wait().ok();
        }
    }
}

/// The keys pressed on the far computer, in order.
fn presses(fake: &Fake) -> Vec<String> {
    fake.events().into_iter().filter(|(_, down)| *down).map(|(key, _)| key).collect()
}

/// Every key pressed on the far computer was let go again.
fn all_let_go(fake: &Fake) -> bool {
    let events = fake.events();
    events.iter().all(|(key, _)| events.iter().rev().find(|(k, _)| k == key).is_some_and(|(_, down)| !down))
}

/// Mouse moves, clicks and wheel turns that reached the far computer.
fn mouse(fake: &Fake) -> usize {
    fake.seen.lock().unwrap().all.iter().filter(|(kind, _)| kind.starts_with("mouse")).count()
}

fn signed_in() -> (Fake, PathBuf) {
    let (fake, settings) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &settings);
    (fake, settings)
}

const OPEN: [&str; 3] = ["ControlLeft", "AltLeft", "KeyT"];

#[test]
#[ignore = "needs Xvfb, xwininfo and python3 with PIL: run by e2e/view-test.sh"]
fn it_types_the_command_only_after_each_look_says_yes_and_leaves_the_desktop_as_found() {
    let (fake, settings) = signed_in();
    fake.desktop.opens_terminal.store(true, Ordering::SeqCst);
    let mut run = Run::start(&fake, &settings, "ls");

    let (question, found) = run.answer("yes");
    assert!(question.contains("desktop"), "{question}");
    assert!(found.exists(), "the first look names a picture that is not there: {found:?}");
    assert_eq!(presses(&fake), Vec::<String>::new(), "a key went out before the first look was answered");

    let (question, _) = run.answer("yes");
    assert!(question.contains("terminal"), "{question}");
    assert_eq!(presses(&fake), OPEN, "only the keys that open a terminal go out before the terminal is seen");
    assert!(fake.desktop.terminal_open.load(Ordering::SeqCst));

    let (question, _) = run.answer("yes");
    assert!(question.contains("came of it"), "{question}");
    assert_eq!(presses(&fake), [&OPEN[..], &["KeyL", "KeyS", "Enter"]].concat());

    let (code, said) = run.finish();
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("as it was found"), "{said}");
    assert_eq!(presses(&fake), [&OPEN[..], &["KeyL", "KeyS", "Enter", "KeyE", "KeyX", "KeyI", "KeyT", "Enter"]].concat());
    assert!(!fake.desktop.terminal_open.load(Ordering::SeqCst), "the terminal was left open");
    assert!(all_let_go(&fake), "a key was left down: {:?}", fake.events());
    assert_eq!(mouse(&fake), 0, "the mouse was moved on the far computer");
    assert!(!found.parent().unwrap().exists(), "the pictures of the far screen were left behind: {found:?}");
}

#[test]
#[ignore = "needs Xvfb, xwininfo and python3 with PIL: run by e2e/view-test.sh"]
fn a_no_at_the_first_look_sends_no_key() {
    let (fake, settings) = signed_in();
    fake.desktop.opens_terminal.store(true, Ordering::SeqCst);
    let mut run = Run::start(&fake, &settings, "ls");
    let (_, found) = run.answer("no");
    let (code, said) = run.finish();
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("No key was sent"), "{said}");
    assert_eq!(presses(&fake), Vec::<String>::new());
    assert_eq!(mouse(&fake), 0, "the mouse was moved on the far computer");
    assert!(!found.parent().unwrap().exists(), "the pictures of the far screen were left behind: {found:?}");
}

#[test]
#[ignore = "needs Xvfb, xwininfo and python3 with PIL: run by e2e/view-test.sh"]
fn a_far_screen_that_keeps_changing_is_left_alone_without_asking() {
    let (fake, settings) = signed_in();
    // Someone at the far computer: its screen changes every 400 ms.
    let (desktop, done) = (fake.desktop.clone(), Arc::new(AtomicBool::new(false)));
    let busy = std::thread::spawn({
        let done = done.clone();
        move || {
            while !done.load(Ordering::SeqCst) {
                desktop.terminal_open.fetch_xor(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(400));
            }
        }
    });
    let (code, said) = Run::start(&fake, &settings, "ls").finish();
    done.store(true, Ordering::SeqCst);
    busy.join().unwrap();
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("changed") && said.contains("No key was sent"), "{said}");
    assert!(!said.contains("ASK"), "it asked about a screen someone is using:\n{said}");
    assert_eq!(presses(&fake), Vec::<String>::new());
}

#[test]
#[ignore = "needs Xvfb, xwininfo and python3 with PIL: run by e2e/view-test.sh"]
fn when_no_terminal_comes_up_nothing_is_typed() {
    // The far desktop does nothing with Ctrl+Alt+T (a lock screen, another desktop).
    let (fake, settings) = signed_in();
    let mut run = Run::start(&fake, &settings, "ls");
    run.answer("yes");
    let (code, said) = run.finish();
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("no window came up") && said.contains("Nothing was typed"), "{said}");
    assert_eq!(presses(&fake), OPEN);
    assert!(all_let_go(&fake), "a key was left down: {:?}", fake.events());
}
