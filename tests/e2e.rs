//! End to end with no device: the real kvmdeck program against a stand-in KVM server on this machine,
//! over real TLS, HTTP and WebSocket. The stand-in answers the way the Comet's open server code does
//! (sign-in, the check, the live channel), and writes down everything the client sends it.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tungstenite::protocol::Role;
use tungstenite::{Message, WebSocket};

const PASSWORD: &str = "correct horse & 100%";
const TOKEN: &str = "5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal,
    TwoStep,
    TooManyTries,
}

/// Everything the stand-in server saw.
#[derive(Default)]
struct Seen {
    connections: usize,
    logins: Vec<(String, String)>,
    events: Vec<(Instant, String, bool)>,
    session_closed_at: Option<Instant>,
}

struct Fake {
    port: u16,
    fingerprint: String,
    seen: Arc<Mutex<Seen>>,
    token_good: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Fake {
    fn start(mode: Mode) -> Fake {
        Fake::start_on(0, mode)
    }

    /// A new server with a NEW certificate, on the given port (0: any free one).
    fn start_on(port: u16, mode: Mode) -> Fake {
        let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
        let cert = made.cert.der().clone();
        let fingerprint: String = Sha256::digest(cert.as_ref()).iter().map(|b| format!("{b:02x}")).collect();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(made.key_pair.serialize_der().into());
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = Arc::new(
            rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert], key)
                .unwrap(),
        );
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen, token_good, stop) = (Arc::new(Mutex::new(Seen::default())), Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
        let (seen2, good2, stop2) = (seen.clone(), token_good.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            while !stop2.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        seen2.lock().unwrap().connections += 1;
                        let (tls, seen, good) = (tls.clone(), seen2.clone(), good2.clone());
                        std::thread::spawn(move || serve(stream, tls, seen, good, mode));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Fake { port, fingerprint, seen, token_good, stop, thread: Some(thread) }
    }

    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// The key events seen so far, in order, without their times.
    fn events(&self) -> Vec<(String, bool)> {
        self.seen.lock().unwrap().events.iter().map(|(_, key, state)| (key.clone(), *state)).collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

fn unform(text: &str) -> String {
    let bytes = text.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).unwrap()
}

fn answer(stream: &mut impl Write, status: &str, body: &str) {
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).ok();
    stream.flush().ok();
}

fn serve(stream: TcpStream, tls: Arc<rustls::ServerConfig>, seen: Arc<Mutex<Seen>>, token_good: Arc<AtomicBool>, mode: Mode) {
    stream.set_read_timeout(Some(Duration::from_secs(20))).ok();
    let mut s = rustls::StreamOwned::new(rustls::ServerConnection::new(tls).unwrap(), stream);
    let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
    while !head.ends_with(b"\r\n\r\n") {
        match s.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let head = String::from_utf8_lossy(&head).to_string();
    let first = head.lines().next().unwrap_or("").to_string();
    let header =
        |name: &str| head.lines().find_map(|line| line.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string()));
    let signed_in = token_good.load(Ordering::SeqCst) && header("cookie").as_deref() == Some(&format!("auth_token={TOKEN}"));

    if first.starts_with("POST /api/auth/login ") {
        let mut body = vec![0u8; header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0)];
        s.read_exact(&mut body).ok();
        let form: Vec<(String, String)> =
            String::from_utf8_lossy(&body).split('&').filter_map(|pair| pair.split_once('=')).map(|(k, v)| (unform(k), unform(v))).collect();
        let field = |name: &str| form.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).unwrap_or_default();
        seen.lock().unwrap().logins.push((field("user"), field("passwd")));
        match mode {
            Mode::TooManyTries => answer(&mut s, "429 Too Many Requests", r#"{"ok": false, "result": {"error": "RateLimitError"}}"#),
            _ if field("user") != "admin" || field("passwd") != PASSWORD => {
                answer(&mut s, "403 Forbidden", r#"{"ok": false, "result": {"error": "ForbiddenError"}}"#)
            }
            Mode::TwoStep => answer(&mut s, "200 OK", r#"{"ok": true, "result": {"two_step_required": true, "two_step_token": "x", "expires_in": 60}}"#),
            Mode::Normal => answer(&mut s, "200 OK", &format!(r#"{{"ok": true, "result": {{"token": "{TOKEN}", "failed_since_last_success": 0}}}}"#)),
        }
    } else if first.starts_with("GET /api/auth/check ") {
        if signed_in {
            answer(&mut s, "200 OK", r#"{"ok": true, "result": {}}"#)
        } else {
            answer(
                &mut s,
                if header("cookie").is_some() { "403 Forbidden" } else { "401 Unauthorized" },
                r#"{"ok": false, "result": {"error": "UnauthorizedError"}}"#,
            )
        }
    } else if first.starts_with("GET /api/ws") {
        if !signed_in {
            return answer(&mut s, "401 Unauthorized", r#"{"ok": false, "result": {"error": "UnauthorizedError"}}"#);
        }
        let accept = tungstenite::handshake::derive_accept_key(header("sec-websocket-key").unwrap_or_default().as_bytes());
        write!(s, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").ok();
        s.flush().ok();
        let mut ws = WebSocket::from_raw_socket(s, Role::Server, None);
        // Like the real server: some state first, then the "loop" event that says it is ready for events.
        ws.send(Message::Text(r#"{"event_type": "hid", "event": {"online": true}}"#.into())).ok();
        ws.send(Message::Text(r#"{"event_type": "loop", "event": {"version": {"major": 4, "minor": 16}}}"#.into())).ok();
        loop {
            match ws.read() {
                Ok(Message::Text(text)) => {
                    let event: serde_json::Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(event["event_type"], "key", "the client sent something that is not a key event: {text}");
                    seen.lock().unwrap().events.push((
                        Instant::now(),
                        event["event"]["key"].as_str().unwrap().to_string(),
                        event["event"]["state"].as_bool().unwrap(),
                    ));
                }
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => {}
            }
        }
        seen.lock().unwrap().session_closed_at = Some(Instant::now());
    } else {
        answer(&mut s, "404 Not Found", r#"{"ok": false}"#);
    }
}

/// A fresh, empty settings folder for one test.
fn settings() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("settings-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run the real program. Returns its exit code and everything it printed.
fn kvmdeck(settings: &Path, args: &[&str], stdin: Option<&str>) -> (i32, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_kvmdeck"))
        .args(args)
        .env("XDG_CONFIG_HOME", settings)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(text) = stdin {
        child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn sign_in(fake: &Fake, settings: &Path) {
    let (code, said) = kvmdeck(settings, &["login", &fake.host(), "--password-stdin"], Some(&format!("{PASSWORD}\n")));
    assert_eq!(code, 0, "sign-in failed: {said}");
}

fn pairs(list: &[(&str, bool)]) -> Vec<(String, bool)> {
    list.iter().map(|(key, state)| (key.to_string(), *state)).collect()
}

#[test]
fn the_first_sign_in_remembers_the_certificate_and_keeps_the_token_but_never_the_password() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    let (code, said) = kvmdeck(&dir, &["login", &fake.host(), "--password-stdin"], Some(&format!("{PASSWORD}\n")));
    assert_eq!(code, 0, "{said}");
    assert!(said.contains(&fake.fingerprint), "the fingerprint shown is not the server's own: {said}");
    assert_eq!(fake.seen.lock().unwrap().logins, vec![("admin".to_string(), PASSWORD.to_string())]);

    let folder = dir.join("kvmdeck");
    assert_eq!(std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::read_to_string(folder.join(format!("{}.cert", fake.host()))).unwrap(), fake.fingerprint);
    let token = folder.join(format!("{}.token", fake.host()));
    assert_eq!(std::fs::read_to_string(&token).unwrap(), TOKEN);
    assert_eq!(std::fs::metadata(&token).unwrap().permissions().mode() & 0o777, 0o600);
    for file in std::fs::read_dir(&folder).unwrap() {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        assert!(!text.contains(PASSWORD) && !text.contains("correct"), "the password was written to disk");
    }
    assert!(!said.contains(PASSWORD) && !said.contains(TOKEN), "a secret was printed: {said}");

    let (code, said) = kvmdeck(&dir, &["check", &fake.host()], None);
    assert_eq!((code, said.trim()), (0, "signed in"));
}

#[test]
fn typing_sends_each_key_down_then_up_in_order_and_holds_it() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["type", &fake.host(), "aB1", "--hold", "60", "--gap", "30"], None);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("sent 4 key presses and 4 releases") && said.contains("server 4.16"), "{said}");
    assert_eq!(
        fake.events(),
        pairs(&[
            ("KeyA", true),
            ("KeyA", false),
            ("ShiftLeft", true),
            ("KeyB", true),
            ("KeyB", false),
            ("ShiftLeft", false),
            ("Digit1", true),
            ("Digit1", false)
        ])
    );
    let seen = fake.seen.lock().unwrap();
    let held = seen.events[1].0 - seen.events[0].0;
    assert!(held >= Duration::from_millis(50) && held < Duration::from_millis(400), "KeyA was down for {held:?}, asked for 60 ms");
    let gap = seen.events[2].0 - seen.events[1].0;
    assert!(gap >= Duration::from_millis(22), "only {gap:?} before the next key, asked for 30 ms");
}

#[test]
fn the_session_stays_open_a_moment_after_the_last_key() {
    // The real server throws away key events still waiting when a session closes.
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    assert_eq!(kvmdeck(&dir, &["type", &fake.host(), "a", "--gap", "0"], None).0, 0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while fake.seen.lock().unwrap().session_closed_at.is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let seen = fake.seen.lock().unwrap();
    let waited = seen.session_closed_at.expect("the session never closed") - seen.events.last().unwrap().0;
    assert!(waited >= Duration::from_millis(120), "the session closed {waited:?} after the last key");
}

#[test]
fn a_wrong_password_keeps_nothing() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    let (code, said) = kvmdeck(&dir, &["login", &fake.host(), "--password-stdin"], Some("not the password\n"));
    assert_eq!(code, 1);
    assert!(said.contains("refused that user and password"), "{said}");
    assert_eq!(std::fs::read_dir(dir.join("kvmdeck")).unwrap().count(), 0, "something was kept after a refused sign-in");
    let (code, said) = kvmdeck(&dir, &["type", &fake.host(), "a"], None);
    assert_eq!(code, 1, "{said}");
    assert!(fake.events().is_empty());
}

#[test]
fn nothing_is_sent_to_a_kvm_never_signed_in_to() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    for args in [vec!["type", "HOST", "a"], vec!["key", "HOST", "Enter"], vec!["release", "HOST"]] {
        let args: Vec<String> = args.iter().map(|a| a.replace("HOST", &fake.host())).collect();
        let (code, said) = kvmdeck(&dir, &args.iter().map(String::as_str).collect::<Vec<_>>(), None);
        assert_eq!(code, 1, "{said}");
        assert!(said.contains("is not known yet"), "{said}");
    }
    assert_eq!(fake.seen.lock().unwrap().connections, 0, "it connected before any sign-in");
}

#[test]
fn a_token_that_went_bad_sends_nothing_and_says_to_sign_in_again() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    fake.token_good.store(false, Ordering::SeqCst);
    let (code, said) = kvmdeck(&dir, &["type", &fake.host(), "a"], None);
    assert_eq!(code, 1);
    assert!(said.contains("sign-in has run out") && said.contains("kvmdeck login"), "{said}");
    assert!(fake.events().is_empty());
    let (code, said) = kvmdeck(&dir, &["check", &fake.host()], None);
    assert_eq!(code, 1);
    assert!(said.contains("not signed in"), "{said}");
}

#[test]
fn a_changed_certificate_is_refused_before_anything_is_sent_even_the_password() {
    let dir = settings();
    let first = Fake::start(Mode::Normal);
    let port = first.port;
    sign_in(&first, &dir);
    drop(first);
    // Something else now answers at the same address, with another certificate.
    let other = Fake::start_on(port, Mode::Normal);
    for (args, stdin) in
        [(vec!["type", "HOST", "a"], None), (vec!["check", "HOST"], None), (vec!["login", "HOST", "--password-stdin"], Some(format!("{PASSWORD}\n")))]
    {
        let args: Vec<String> = args.iter().map(|a| a.replace("HOST", &other.host())).collect();
        let (code, said) = kvmdeck(&dir, &args.iter().map(String::as_str).collect::<Vec<_>>(), stdin.as_deref());
        assert_eq!(code, 1, "{said}");
        assert!(said.contains("not the one remembered"), "{said}");
    }
    let seen = other.seen.lock().unwrap();
    assert!(seen.logins.is_empty(), "the password was sent to a server with the wrong certificate");
    assert!(seen.events.is_empty());
}

#[test]
fn a_second_sign_in_step_and_too_many_tries_are_said_plainly() {
    for (mode, words) in [(Mode::TwoStep, "second sign-in step"), (Mode::TooManyTries, "too many tries")] {
        let (fake, dir) = (Fake::start(mode), settings());
        let (code, said) = kvmdeck(&dir, &["login", &fake.host(), "--password-stdin"], Some(&format!("{PASSWORD}\n")));
        assert_eq!(code, 1);
        assert!(said.contains(words), "{said}");
        assert_eq!(std::fs::read_dir(dir.join("kvmdeck")).unwrap().count(), 0);
    }
}

#[test]
fn release_lets_go_of_every_key_and_presses_none() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["release", &fake.host()], None);
    assert_eq!(code, 0, "{said}");
    let events = fake.events();
    assert_eq!(events.len(), 111);
    assert!(events.iter().all(|(_, state)| !state), "release pressed a key");
    assert!(events.contains(&("KeyW".to_string(), false)) && events.contains(&("ControlLeft".to_string(), false)));
}

#[test]
fn text_from_standard_input_is_typed_without_its_final_line_end() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["type", &fake.host(), "-"], Some("hi\n"));
    assert_eq!(code, 0, "{said}");
    assert_eq!(fake.events(), pairs(&[("KeyH", true), ("KeyH", false), ("KeyI", true), ("KeyI", false)]));
}

#[test]
fn a_character_it_cannot_type_stops_before_anything_is_sent() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["type", &fake.host(), "abc é"], None);
    assert_eq!(code, 1);
    assert!(said.contains("cannot type the character"), "{said}");
    assert!(fake.events().is_empty(), "part of the text was typed");
}

#[test]
fn stopping_part_way_lets_go_of_the_key_it_was_holding() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let child = Command::new(env!("CARGO_BIN_EXE_kvmdeck"))
        .args(["type", &fake.host(), "ab", "--hold", "8000"])
        .env("XDG_CONFIG_HOME", &dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while fake.events().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fake.events(), pairs(&[("KeyA", true)]), "KeyA should be down and held");
    assert!(Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap().success());
    let stopped = Instant::now();
    let out = child.wait_with_output().unwrap();
    assert!(stopped.elapsed() < Duration::from_secs(3), "it took {:?} to stop", stopped.elapsed());
    assert_eq!(out.status.code(), Some(130));
    assert!(String::from_utf8_lossy(&out.stdout).contains("let go of every key"), "{}", String::from_utf8_lossy(&out.stdout));
    assert_eq!(fake.events(), pairs(&[("KeyA", true), ("KeyA", false)]), "KeyA must be released and KeyB never pressed");
}
