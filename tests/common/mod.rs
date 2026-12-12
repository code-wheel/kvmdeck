//! The stand-in KVM server the end-to-end tests run against, and the helpers to run the real program.
//! It answers the way the Comet's open server code does, and writes down everything the client sends it.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tungstenite::protocol::Role;
use tungstenite::{Message, WebSocket};

pub const PASSWORD: &str = "correct horse & 100%";
pub const TOKEN: &str = "5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e";

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Normal,
    TwoStep,
    TooManyTries,
}

/// Everything the stand-in server saw.
#[derive(Default)]
pub struct Seen {
    pub connections: usize,
    pub logins: Vec<(String, String)>,
    pub events: Vec<(Instant, String, bool)>,
    pub session_closed_at: Option<Instant>,
    /// Every event on the live channel, keys and mouse alike: its kind and its body.
    pub all: Vec<(String, serde_json::Value)>,
    pub pictures_served: usize,
}

pub struct Fake {
    pub port: u16,
    pub fingerprint: String,
    pub seen: Arc<Mutex<Seen>>,
    pub token_good: Arc<AtomicBool>,
    pub stop: Arc<AtomicBool>,
    pub thread: Option<JoinHandle<()>>,
}

impl Fake {
    pub fn start(mode: Mode) -> Fake {
        Fake::start_on(0, mode)
    }

    /// A new server with a NEW certificate, on the given port (0: any free one).
    pub fn start_on(port: u16, mode: Mode) -> Fake {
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

    pub fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// The key events seen so far, in order, without their times.
    pub fn events(&self) -> Vec<(String, bool)> {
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

pub fn unform(text: &str) -> String {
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

pub fn answer(stream: &mut impl Write, status: &str, body: &str) {
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).ok();
    stream.flush().ok();
}

pub fn serve(stream: TcpStream, tls: Arc<rustls::ServerConfig>, seen: Arc<Mutex<Seen>>, token_good: Arc<AtomicBool>, mode: Mode) {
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
    } else if first.starts_with("GET /api/streamer/snapshot") {
        if !signed_in {
            return answer(&mut s, "401 Unauthorized", r#"{"ok": false, "result": {"error": "UnauthorizedError"}}"#);
        }
        let jpeg = picture();
        seen.lock().unwrap().pictures_served += 1;
        write!(s, "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", jpeg.len()).ok();
        s.write_all(&jpeg).ok();
        s.flush().ok();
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
                    let kind = event["event_type"].as_str().unwrap_or("").to_string();
                    seen.lock().unwrap().all.push((kind.clone(), event["event"].clone()));
                    if kind != "key" {
                        continue;
                    }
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
pub fn settings() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("settings-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run the real program. Returns its exit code and everything it printed.
pub fn kvmdeck(settings: &Path, args: &[&str], stdin: Option<&str>) -> (i32, String) {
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

pub fn sign_in(fake: &Fake, settings: &Path) {
    let (code, said) = kvmdeck(settings, &["login", &fake.host(), "--password-stdin"], Some(&format!("{PASSWORD}\n")));
    assert_eq!(code, 0, "sign-in failed: {said}");
}

pub fn pairs(list: &[(&str, bool)]) -> Vec<(String, bool)> {
    list.iter().map(|(key, state)| (key.to_string(), *state)).collect()
}

/// The far screen the stand-in shows: four plain blocks, so a test can tell the picture arrived the right way up.
pub const PICTURE_SIZE: (u16, u16) = (320, 180);
pub const PICTURE_BLOCKS: [[u8; 3]; 4] = [[220, 30, 30], [30, 200, 30], [30, 30, 220], [240, 240, 240]]; // top left, top right, bottom left, bottom right

pub fn picture() -> Vec<u8> {
    let (w, h) = (PICTURE_SIZE.0 as usize, PICTURE_SIZE.1 as usize);
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            rgb.extend_from_slice(&PICTURE_BLOCKS[(y >= h / 2) as usize * 2 + (x >= w / 2) as usize]);
        }
    }
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 95).encode(&rgb, PICTURE_SIZE.0, PICTURE_SIZE.1, jpeg_encoder::ColorType::Rgb).unwrap();
    jpeg
}
