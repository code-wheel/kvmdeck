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
    pub live_pictures_sent: usize,
    pub video_frames_sent: usize,
    pub key_frames_asked: usize,
    /// Every `set_params` request: what it asked for.
    pub params_set: Vec<String>,
    /// Times the client asked for the video to be started afresh.
    pub video_restarts: usize,
    pub sessions_opened: usize,
    /// Live channels the server closed because the client stopped answering its "are you there".
    pub dropped_for_silence: usize,
    /// Times a client said "still here" on the live channel (the server's own ping).
    pub still_here: usize,
    /// Requests that came with a sign-in token, good or not.
    pub tokens_offered: usize,
}

/// The far computer's desktop, for tests that drive it through the KVM: it answers keys as a Linux desktop
/// does, and the picture shows what is open.
#[derive(Default)]
pub struct Desktop {
    /// Ctrl+Alt+T opens a terminal there, and `exit` then Enter closes it. When off, keys change nothing there.
    pub opens_terminal: AtomicBool,
    /// A terminal is open: the picture shows it, a black box in the middle of the screen.
    pub terminal_open: AtomicBool,
}

impl Desktop {
    /// What the desktop does with the key just pressed: the last of `events`.
    fn answer(&self, events: &[(Instant, String, bool)]) {
        let Some(((_, key, true), before)) = events.split_last() else { return };
        let down = |name: &str| before.iter().rev().find(|(_, k, _)| k == name).is_some_and(|(_, _, down)| *down);
        if key == "KeyT" && down("ControlLeft") && down("AltLeft") {
            self.terminal_open.store(true, Ordering::SeqCst);
        }
        // The line typed since the Enter before, as the keys pressed for it, last first.
        let line: Vec<&str> = before.iter().rev().take_while(|(_, k, _)| k != "Enter").filter(|(_, _, down)| *down).map(|(_, k, _)| k.as_str()).collect();
        if key == "Enter" && line == ["KeyT", "KeyI", "KeyX", "KeyE"] {
            self.terminal_open.store(false, Ordering::SeqCst);
        }
    }
}

pub struct Fake {
    pub port: u16,
    pub fingerprint: String,
    /// The certificate it presents to new connections.
    pub identity: Arc<Mutex<Arc<rustls::ServerConfig>>>,
    pub seen: Arc<Mutex<Seen>>,
    pub token_good: Arc<AtomicBool>,
    /// How long a sign-in lasts, the way a Comet's does: this long after it is made, and again from the
    /// moment it hears "still here" with less than half of it left. None (the default): for as long as asked.
    pub sign_in_lasts: Arc<Mutex<Option<Duration>>>,
    /// When the sign-in runs out, if it does.
    runs_out_at: Arc<Mutex<Option<Instant>>>,
    /// Whether this KVM has H.264 video to give (`/api/media/ws`). When not, clients fall back to the JPEG run.
    pub video: Arc<AtomicBool>,
    /// The KVM's encoder is set to H.264. It starts out NOT (as a Comet left in H.265): the video route then
    /// connects but stays silent until a client asks for H.264 with `set_params?video_format=0`.
    pub encoding_h264: Arc<AtomicBool>,
    /// The video route connects and answers, but never sends a frame, whatever is asked.
    pub video_stuck: Arc<AtomicBool>,
    /// The video route sends frames that lack the stream header (as when a client joins a stream that does
    /// not repeat it), until the video is started afresh with `/api/streamer/reset`.
    pub headerless: Arc<AtomicBool>,
    /// The KVM is running its own video pipeline for its web page, as a Comet does by default. The standard
    /// video program is then off: the H.264 route is silent, the run of JPEGs is not there and there are no
    /// stills, until a client asks for the standard one with `set_params?gl_webrtc=false`
    /// (`gl_webrtc=true` turns it back on, as the Comet's web page does). It starts out ON.
    pub own_pipeline: Arc<AtomicBool>,
    /// Whether this KVM has a live picture to give (`/streamer/stream`). When not, clients must ask for stills.
    pub live: Arc<AtomicBool>,
    /// The far computer is sending the KVM a picture. When it is not (its screen asleep, off or unplugged),
    /// the KVM is as a real Comet was: it says so when asked about its video (`source.online` false,
    /// `real_resolution` "no_signal"), its H.264 route connects and stays silent, its run of JPEGs answers
    /// 502, and it has no still to give.
    pub signal: Arc<AtomicBool>,
    /// The far computer's screen is asleep and wakes when a key or the mouse reaches it: the first event on
    /// the live channel brings the signal back.
    pub wakes_on_input: Arc<AtomicBool>,
    /// The H.264 video is marked the way a real Comet's is (see `AsAComet`): not Baseline, and with every
    /// picture's count written in the stream, in twos. The pictures themselves are the same.
    pub comet_video: Arc<AtomicBool>,
    /// Counts the times the test cut every open connection.
    pub cuts: Arc<AtomicUsize>,
    /// Whether new live channels are let in. When not, the KVM is "there but not ready", as after a restart.
    pub letting_in: Arc<AtomicBool>,
    /// The far computer's desktop. It stays as it is whatever is typed, unless a test asks otherwise.
    pub desktop: Arc<Desktop>,
    /// The far screen's size: `PICTURE_SIZE` unless a test asks for another before a client connects.
    pub picture_size: Arc<Mutex<(u16, u16)>>,
    pub stop: Arc<AtomicBool>,
    pub thread: Option<JoinHandle<()>>,
}

impl Fake {
    /// A fresh certificate the server makes for itself, and its fingerprint.
    fn new_identity() -> (Arc<rustls::ServerConfig>, String) {
        let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
        let cert = made.cert.der().clone();
        let fingerprint: String = Sha256::digest(cert.as_ref()).iter().map(|b| format!("{b:02x}")).collect();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(made.key_pair.serialize_der().into());
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        (Arc::new(tls), fingerprint)
    }

    /// From now on something else answers at this address: another certificate, and a clean record.
    /// (Same listener, so no other test can take the address in between.)
    pub fn become_an_impostor(&mut self) {
        let (tls, fingerprint) = Fake::new_identity();
        *self.identity.lock().unwrap() = tls;
        self.fingerprint = fingerprint;
        *self.seen.lock().unwrap() = Seen::default();
    }

    pub fn start(mode: Mode) -> Fake {
        let (tls, fingerprint) = Fake::new_identity();
        let identity = Arc::new(Mutex::new(tls));
        let identity2 = identity.clone();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen, token_good, stop) = (Arc::new(Mutex::new(Seen::default())), Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
        let (live, cuts, letting_in) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(true)));
        let video = Arc::new(AtomicBool::new(true));
        let video2 = video.clone();
        let (encoding_h264, video_stuck) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (encoding2, stuck2) = (encoding_h264.clone(), video_stuck.clone());
        let own_pipeline = Arc::new(AtomicBool::new(true));
        let own2 = own_pipeline.clone();
        let headerless = Arc::new(AtomicBool::new(false));
        let headerless2 = headerless.clone();
        let (signal, wakes_on_input) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
        let (signal2, wakes2) = (signal.clone(), wakes_on_input.clone());
        let comet_video = Arc::new(AtomicBool::new(false));
        let comet_video2 = comet_video.clone();
        let desktop = Arc::new(Desktop::default());
        let desktop2 = desktop.clone();
        let picture_size = Arc::new(Mutex::new(PICTURE_SIZE));
        let picture_size2 = picture_size.clone();
        let (sign_in_lasts, runs_out_at) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)));
        let (lasts2, runs_out2) = (sign_in_lasts.clone(), runs_out_at.clone());
        let (viewers2, viewer_left2) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(None)));
        let (seen2, good2, stop2, live2, cuts2, letting2) = (seen.clone(), token_good.clone(), stop.clone(), live.clone(), cuts.clone(), letting_in.clone());
        let thread = std::thread::spawn(move || {
            while !stop2.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        seen2.lock().unwrap().connections += 1;
                        let (tls, seen, good) = (identity2.lock().unwrap().clone(), seen2.clone(), good2.clone());
                        let lines = Lines {
                            video: video2.clone(),
                            encoding_h264: encoding2.clone(),
                            video_stuck: stuck2.clone(),
                            own_pipeline: own2.clone(),
                            headerless: headerless2.clone(),
                            signal: signal2.clone(),
                            wakes_on_input: wakes2.clone(),
                            comet_video: comet_video2.clone(),
                            live: live2.clone(),
                            cuts: cuts2.clone(),
                            letting_in: letting2.clone(),
                            desktop: desktop2.clone(),
                            sign_in_lasts: lasts2.clone(),
                            runs_out_at: runs_out2.clone(),
                            viewers: viewers2.clone(),
                            viewer_left: viewer_left2.clone(),
                            picture_size: picture_size2.clone(),
                        };
                        std::thread::spawn(move || serve(stream, tls, seen, good, mode, lines));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Fake {
            port,
            fingerprint,
            identity,
            seen,
            token_good,
            sign_in_lasts,
            runs_out_at,
            video,
            encoding_h264,
            video_stuck,
            own_pipeline,
            headerless,
            signal,
            wakes_on_input,
            comet_video,
            live,
            cuts,
            letting_in,
            desktop,
            picture_size,
            stop,
            thread: Some(thread),
        }
    }

    /// Cut every open connection, as a network drop would. New ones are welcome straight away.
    pub fn cut_connections(&self) {
        self.cuts.fetch_add(1, Ordering::SeqCst);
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

/// The switches a test can flip while connections are open.
pub struct Lines {
    video: Arc<AtomicBool>,
    encoding_h264: Arc<AtomicBool>,
    video_stuck: Arc<AtomicBool>,
    own_pipeline: Arc<AtomicBool>,
    headerless: Arc<AtomicBool>,
    signal: Arc<AtomicBool>,
    wakes_on_input: Arc<AtomicBool>,
    comet_video: Arc<AtomicBool>,
    live: Arc<AtomicBool>,
    cuts: Arc<AtomicUsize>,
    letting_in: Arc<AtomicBool>,
    desktop: Arc<Desktop>,
    sign_in_lasts: Arc<Mutex<Option<Duration>>>,
    runs_out_at: Arc<Mutex<Option<Instant>>>,
    /// Live channels open that ask for the picture (`/api/ws`, `stream` not 0), and when the last one closed.
    viewers: Arc<AtomicUsize>,
    viewer_left: Arc<Mutex<Option<Instant>>>,
    picture_size: Arc<Mutex<(u16, u16)>>,
}

/// Whether the KVM's standard video program (uStreamer) is running, as a Comet's server decides it (read in
/// its code, 2026-12-16): only while some live channel asks for the picture, or for 10 seconds after the
/// last one closed, and never while the KVM shows its own video. Stills come from it, and the KVM's video
/// state is empty (`streamer` null) while it is off.
fn video_program_running(lines: &Lines) -> bool {
    let recently = lines.viewer_left.lock().unwrap().is_some_and(|left| left.elapsed() < Duration::from_secs(10));
    !lines.own_pipeline.load(Ordering::SeqCst) && (lines.viewers.load(Ordering::SeqCst) > 0 || recently)
}

/// Marks H.264 video from the stand-in's encoder the way a real Comet's video is marked, without changing
/// a picture in it. Two things differ, and a decoder treats video differently for them:
/// - the kind: a Comet says High profile, where this encoder (like a PiKVM's) says Baseline. Here it says
///   Main, which every piece of this video is allowed in. For anything but Baseline a decoder holds one
///   picture back, in case later ones belong before it.
/// - the count: a Comet numbers its pictures in the stream itself, in twos (0, 2, 4...), as most encoders
///   do. This encoder leaves the number out, to be worked out from the order of arrival. Here every
///   picture gets its number, in twos.
pub struct AsAComet {
    /// How many bits each picture's place in the order of arrival takes (the stream header says).
    arrival_bits: usize,
}

impl AsAComet {
    pub fn new() -> AsAComet {
        AsAComet { arrival_bits: 0 }
    }

    /// One frame as the encoder made it, marked as a Comet would have.
    pub fn mark(&mut self, frame: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for unit in Self::units(frame) {
            let kind = unit[0] & 0x1f;
            let mut bits = Self::bits(&unit[1..]);
            if kind == 7 {
                // The stream header. Its first byte is the kind of video: 77 is Main.
                for (i, bit) in bits.iter_mut().take(8).enumerate() {
                    *bit = 77 >> (7 - i) & 1 == 1;
                }
                let mut at = 24; // the kind, what it keeps to, the level
                Self::number(&bits, &mut at); // which header this is
                self.arrival_bits = Self::number(&bits, &mut at) as usize + 4;
                let here = at;
                assert_eq!(Self::number(&bits, &mut at), 2, "this encoder is expected to leave the picture count out");
                // In its place: "the count is in the stream" (0), in 16 bits (written as 12, four less).
                bits.splice(here..at, [true, false, false, false, true, true, false, true]);
                // The header ends with a 1 and zeros up to a whole byte: put that ending on again.
                while bits.pop() != Some(true) {}
                bits.push(true);
                while bits.len() % 8 != 0 {
                    bits.push(false);
                }
            } else if kind == 1 || kind == 5 {
                // A picture. After its place in the order of arrival (and, for a key frame, its key frame
                // number) goes its count: twice its place.
                let mut at = 0;
                for _ in 0..3 {
                    Self::number(&bits, &mut at); // where it starts, what sort it is, which settings it uses
                }
                let arrival = bits[at..at + self.arrival_bits].iter().fold(0u32, |n, bit| n << 1 | *bit as u32);
                at += self.arrival_bits;
                if kind == 5 {
                    Self::number(&bits, &mut at);
                }
                let count = (arrival * 2) & 0xffff;
                bits.splice(at..at, (0..16).map(|i| count >> (15 - i) & 1 == 1));
            }
            out.extend([0, 0, 0, 1, unit[0]]);
            let mut zeros = 0;
            for byte in bits.chunks(8).map(|byte| byte.iter().fold(0u8, |n, bit| n << 1 | *bit as u8)) {
                if zeros >= 2 && byte <= 3 {
                    out.push(3); // the guard that keeps video bytes from looking like the start of a unit
                    zeros = 0;
                }
                out.push(byte);
                zeros = if byte == 0 { zeros + 1 } else { 0 };
            }
        }
        out
    }

    /// The units a frame is made of, each without the marker before it.
    fn units(frame: &[u8]) -> Vec<&[u8]> {
        let starts: Vec<usize> = (0..frame.len().saturating_sub(2)).filter(|&at| frame[at..at + 3] == [0, 0, 1]).map(|at| at + 3).collect();
        let mut out = Vec::new();
        for (i, &start) in starts.iter().enumerate() {
            let mut end = starts.get(i + 1).map_or(frame.len(), |next| next - 3);
            while end > start && frame[end - 1] == 0 {
                end -= 1;
            }
            out.push(&frame[start..end]);
        }
        out
    }

    /// A unit's bytes as bits, with the guard bytes taken out.
    fn bits(bytes: &[u8]) -> Vec<bool> {
        let (mut out, mut zeros) = (Vec::new(), 0);
        for &byte in bytes {
            if zeros >= 2 && byte == 3 {
                zeros = 0;
                continue;
            }
            out.extend((0..8).map(|i| byte >> (7 - i) & 1 == 1));
            zeros = if byte == 0 { zeros + 1 } else { 0 };
        }
        out
    }

    /// A number written the way H.264 writes its small ones: some zeros, a one, then as many more bits.
    fn number(bits: &[bool], at: &mut usize) -> u32 {
        let mut zeros = 0;
        while !bits[*at] {
            zeros += 1;
            *at += 1;
        }
        *at += 1;
        let more = bits[*at..*at + zeros].iter().fold(0u32, |n, bit| n << 1 | *bit as u32);
        *at += zeros;
        (1 << zeros) - 1 + more
    }
}

pub fn serve(stream: TcpStream, tls: Arc<rustls::ServerConfig>, seen: Arc<Mutex<Seen>>, token_good: Arc<AtomicBool>, mode: Mode, lines: Lines) {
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
    let ran_out = lines.runs_out_at.lock().unwrap().is_some_and(|at| Instant::now() >= at);
    let signed_in = token_good.load(Ordering::SeqCst) && !ran_out && header("cookie").as_deref() == Some(&format!("auth_token={TOKEN}"));
    if header("cookie").is_some_and(|cookie| cookie.contains("auth_token=")) {
        seen.lock().unwrap().tokens_offered += 1;
    }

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
            Mode::Normal => {
                *lines.runs_out_at.lock().unwrap() = lines.sign_in_lasts.lock().unwrap().map(|lasts| Instant::now() + lasts);
                answer(&mut s, "200 OK", &format!(r#"{{"ok": true, "result": {{"token": "{TOKEN}", "failed_since_last_success": 0}}}}"#))
            }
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
        // Like the real server: a still is the video program's, and with it off, or with no picture coming
        // in, there is none.
        if !video_program_running(&lines) || !lines.signal.load(Ordering::SeqCst) {
            return answer(&mut s, "503 Service Unavailable", r#"{"ok": false, "result": {"error": "UnavailableError"}}"#);
        }
        let jpeg = far_screen_jpeg(lines.desktop.terminal_open.load(Ordering::SeqCst), *lines.picture_size.lock().unwrap());
        seen.lock().unwrap().pictures_served += 1;
        write!(s, "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", jpeg.len()).ok();
        s.write_all(&jpeg).ok();
        s.flush().ok();
    } else if first.starts_with("POST /api/streamer/reset") {
        if !signed_in {
            return answer(&mut s, "401 Unauthorized", r#"{"ok": false, "result": {"error": "UnauthorizedError"}}"#);
        }
        // The video program starts afresh: from here on the stream begins with its header again.
        lines.headerless.store(false, Ordering::SeqCst);
        seen.lock().unwrap().video_restarts += 1;
        answer(&mut s, "200 OK", r#"{"ok": true, "result": {}}"#);
    } else if first.starts_with("GET /api/streamer ") {
        if !signed_in {
            return answer(&mut s, "401 Unauthorized", r#"{"ok": false, "result": {"error": "UnauthorizedError"}}"#);
        }
        // What the real server says about its video: settings, and the video program (null while it is not running).
        let running = video_program_running(&lines);
        let size = *lines.picture_size.lock().unwrap();
        // The source as a real Comet gave it with the far screen asleep, and with it awake.
        let source = if lines.signal.load(Ordering::SeqCst) {
            serde_json::json!({ "online": true, "resolution": { "width": size.0, "height": size.1 } })
        } else {
            serde_json::json!({ "online": false, "real_resolution": "no_signal", "resolution": { "height": 0, "width": 0 } })
        };
        let state = serde_json::json!({ "ok": true, "result": {
            "params": { "video_format": if lines.encoding_h264.load(Ordering::SeqCst) { 0 } else { 1 }, "desired_fps": 30, "h264_bitrate": 5000 },
            "streamer": if running {
                serde_json::json!({ "source": source, "h264": { "online": true } })
            } else if lines.own_pipeline.load(Ordering::SeqCst) {
                // As a real Comet showing its own video answered (2026-12-16): its WebRTC client stands in for the
                // video program, says what comes in, and that nothing is captured. (With no picture coming in it
                // was not seen; taken to say "no_signal", as its video program does.)
                let coming_in = if lines.signal.load(Ordering::SeqCst) { format!("{}x{}@60", size.0, size.1) } else { "no_signal".into() };
                serde_json::json!({
                    "source": { "online": false, "real_resolution": coming_in, "resolution": { "width": 0, "height": 0 }, "captured_fps": 0 },
                    "hdmi": { "out_signal": false, "signal": false },
                    "encoder": { "type": "H264", "quality": 0 },
                })
            } else {
                serde_json::Value::Null
            },
        }});
        answer(&mut s, "200 OK", &state.to_string());
    } else if first.starts_with("POST /api/streamer/set_params") {
        if !signed_in {
            return answer(&mut s, "401 Unauthorized", r#"{"ok": false, "result": {"error": "UnauthorizedError"}}"#);
        }
        let asked = first.split(' ').nth(1).and_then(|path| path.split_once('?')).map(|(_, query)| query.to_string()).unwrap_or_default();
        // Like the real server: the mode switch first; other settings do nothing while its own pipeline is on.
        if asked.split('&').any(|pair| pair == "gl_webrtc=false" || pair == "gl_webrtc=0") {
            lines.own_pipeline.store(false, Ordering::SeqCst);
        }
        if asked.split('&').any(|pair| pair == "gl_webrtc=true" || pair == "gl_webrtc=1") {
            lines.own_pipeline.store(true, Ordering::SeqCst);
        }
        if asked.split('&').any(|pair| pair == "video_format=0") && !lines.own_pipeline.load(Ordering::SeqCst) {
            lines.encoding_h264.store(true, Ordering::SeqCst);
        }
        seen.lock().unwrap().params_set.push(asked);
        answer(&mut s, "200 OK", r#"{"ok": true, "result": {}}"#);
    } else if first.starts_with("GET /api/media/ws") {
        if !signed_in {
            return answer(&mut s, "401 Unauthorized", r#"{"ok": false, "result": {"error": "UnauthorizedError"}}"#);
        }
        if !lines.video.load(Ordering::SeqCst) {
            return answer(&mut s, "404 Not Found", r#"{"ok": false}"#);
        }
        let accept = tungstenite::handshake::derive_accept_key(header("sec-websocket-key").unwrap_or_default().as_bytes());
        write!(s, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").ok();
        s.flush().ok();
        s.sock.set_read_timeout(Some(Duration::from_millis(5))).ok();
        let cuts_at_start = lines.cuts.load(Ordering::SeqCst);
        let mut ws = WebSocket::from_raw_socket(s, Role::Server, None);
        // Like the real server: first what it can send, then, once asked to start, one frame a message:
        // a 1, then whether it is a key frame, then the H.264 bytes.
        ws.send(Message::Text(r#"{"event_type": "media", "event": {"video": {"h264": {"profile_level_id": "42E01F"}}}}"#.into())).ok();
        let size = *lines.picture_size.lock().unwrap();
        let far_screen = |terminal: bool| {
            openh264::formats::YUVBuffer::from_rgb_source(openh264::formats::RgbSliceU8::new(
                &far_screen_rgb(terminal, size),
                (size.0 as usize, size.1 as usize),
            ))
        };
        let (mut showing, mut screen) = (false, far_screen(false));
        let mut encoder: Option<openh264::encoder::Encoder> = None;
        let mut as_a_comet = AsAComet::new();
        let (mut key_wanted, mut last_frame) = (true, Instant::now() - Duration::from_secs(1));
        while token_good.load(Ordering::SeqCst) && lines.cuts.load(Ordering::SeqCst) == cuts_at_start {
            match ws.read() {
                Ok(Message::Text(text)) if text.contains(r#""start""#) => encoder = Some(openh264::encoder::Encoder::new().unwrap()),
                Ok(Message::Binary(asked)) => match asked.first() {
                    Some(0) => drop(ws.send(Message::Binary(vec![255]))), // "are you there": yes
                    Some(1) => {
                        key_wanted = true;
                        seen.lock().unwrap().key_frames_asked += 1;
                    }
                    _ => {}
                },
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => {}
            }
            let sending = !lines.own_pipeline.load(Ordering::SeqCst)
                && lines.encoding_h264.load(Ordering::SeqCst)
                && !lines.video_stuck.load(Ordering::SeqCst)
                && lines.signal.load(Ordering::SeqCst);
            if let Some(encoder) = encoder.as_mut().filter(|_| sending && last_frame.elapsed() >= Duration::from_millis(33)) {
                if lines.headerless.load(Ordering::SeqCst) {
                    // A piece of picture with no header before it: real H.264 markings, nothing a decoder can begin from.
                    last_frame = Instant::now();
                    key_wanted = true; // once the video is started afresh, begin with a key frame
                    if ws.send(Message::Binary(vec![1, 0, 0, 0, 0, 1, 0x41, 0x9a, 0x24, 0x6c, 0x41, 0x7f, 0xfe, 0xc4, 0xb0])).is_err() {
                        break;
                    }
                    seen.lock().unwrap().video_frames_sent += 1;
                    continue;
                }
                if key_wanted {
                    encoder.force_intra_frame();
                }
                let terminal = lines.desktop.terminal_open.load(Ordering::SeqCst);
                if terminal != showing {
                    (showing, screen) = (terminal, far_screen(terminal));
                }
                let mut frame = encoder.encode(&screen).unwrap().to_vec();
                last_frame = Instant::now();
                if frame.is_empty() {
                    continue; // the encoder had nothing new to say about an unchanged screen
                }
                // (Every frame goes through the marker, used or not, so it always knows the stream's header.)
                let marked = as_a_comet.mark(&frame);
                if lines.comet_video.load(Ordering::SeqCst) {
                    frame = marked;
                }
                let mut message = vec![1, key_wanted as u8];
                message.extend(frame);
                if ws.send(Message::Binary(message)).is_err() {
                    break;
                }
                key_wanted = false;
                seen.lock().unwrap().video_frames_sent += 1;
            }
        }
    } else if first.starts_with("GET /streamer/stream") {
        if !signed_in {
            return answer(&mut s, "401 Unauthorized", r#"{"ok": false, "result": {"error": "UnauthorizedError"}}"#);
        }
        if !lines.live.load(Ordering::SeqCst) {
            return answer(&mut s, "404 Not Found", r#"{"ok": false}"#);
        }
        if lines.own_pipeline.load(Ordering::SeqCst) || !lines.signal.load(Ordering::SeqCst) {
            // The standard video program is not running, or has no picture coming in: the web server in front
            // of it has nothing to pass on.
            return answer(&mut s, "502 Bad Gateway", r#"{"ok": false}"#);
        }
        // The shape uStreamer sends: one picture after another, each with its own few header lines.
        write!(s, "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace;boundary=boundarydonotcross\r\nConnection: close\r\n\r\n").ok();
        let cuts_at_start = lines.cuts.load(Ordering::SeqCst);
        while token_good.load(Ordering::SeqCst) && lines.cuts.load(Ordering::SeqCst) == cuts_at_start && lines.signal.load(Ordering::SeqCst) {
            let jpeg = far_screen_jpeg(lines.desktop.terminal_open.load(Ordering::SeqCst), *lines.picture_size.lock().unwrap());
            let sent = write!(s, "--boundarydonotcross\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nX-Timestamp: 0.0\r\n\r\n", jpeg.len())
                .and_then(|_| s.write_all(&jpeg))
                .and_then(|_| s.write_all(b"\r\n"))
                .and_then(|_| s.flush());
            if sent.is_err() {
                break;
            }
            seen.lock().unwrap().live_pictures_sent += 1;
            std::thread::sleep(Duration::from_millis(33));
        }
    } else if first.starts_with("GET /api/ws") {
        if !signed_in {
            return answer(&mut s, "401 Unauthorized", r#"{"ok": false, "result": {"error": "UnauthorizedError"}}"#);
        }
        if !lines.letting_in.load(Ordering::SeqCst) {
            return answer(&mut s, "503 Service Unavailable", r#"{"ok": false, "result": {"error": "UnavailableError"}}"#);
        }
        let accept = tungstenite::handshake::derive_accept_key(header("sec-websocket-key").unwrap_or_default().as_bytes());
        write!(s, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").ok();
        s.flush().ok();
        // Look up from waiting every so often, to see whether the test has cut the connections.
        s.sock.set_read_timeout(Some(Duration::from_millis(50))).ok();
        let cuts_at_start = lines.cuts.load(Ordering::SeqCst);
        seen.lock().unwrap().sessions_opened += 1;
        // Like the real server: a channel asks for the picture unless it says `stream=0`.
        let viewer = !(first.contains("stream=0") || first.contains("stream=false"));
        if viewer {
            lines.viewers.fetch_add(1, Ordering::SeqCst);
        }
        let mut ws = WebSocket::from_raw_socket(s, Role::Server, None);
        // Like the real server: every so often it asks "are you there", and a client that has not answered
        // by the next time is cut off.
        let (mut asked_at, mut answered) = (Instant::now(), true);
        // Like the real server: some state first, then the "loop" event that says it is ready for events.
        ws.send(Message::Text(r#"{"event_type": "hid", "event": {"online": true}}"#.into())).ok();
        ws.send(Message::Text(r#"{"event_type": "loop", "event": {"version": {"major": 4, "minor": 16}}}"#.into())).ok();
        loop {
            match ws.read() {
                Ok(Message::Text(text)) => {
                    let event: serde_json::Value = serde_json::from_str(&text).unwrap();
                    let kind = event["event_type"].as_str().unwrap_or("").to_string();
                    seen.lock().unwrap().all.push((kind.clone(), event["event"].clone()));
                    if lines.wakes_on_input.load(Ordering::SeqCst) {
                        lines.signal.store(true, Ordering::SeqCst); // a key or the mouse wakes a sleeping screen
                    }
                    if kind != "key" {
                        continue;
                    }
                    let mut seen = seen.lock().unwrap();
                    seen.events.push((Instant::now(), event["event"]["key"].as_str().unwrap().to_string(), event["event"]["state"].as_bool().unwrap()));
                    if lines.desktop.opens_terminal.load(Ordering::SeqCst) {
                        lines.desktop.answer(&seen.events);
                    }
                }
                Ok(Message::Pong(_)) => answered = true,
                // "Still here": the server's own ping. Like a Comet's, it starts the sign-in's full time
                // again, but only once less than half of it is left.
                Ok(Message::Binary(ping)) if ping == [0] => {
                    seen.lock().unwrap().still_here += 1;
                    if let Some(lasts) = *lines.sign_in_lasts.lock().unwrap() {
                        let mut runs_out_at = lines.runs_out_at.lock().unwrap();
                        if runs_out_at.is_some_and(|at| at.saturating_duration_since(Instant::now()) < lasts / 2) {
                            *runs_out_at = Some(Instant::now() + lasts);
                        }
                    }
                    ws.send(Message::Binary(vec![255])).ok();
                }
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    if lines.cuts.load(Ordering::SeqCst) != cuts_at_start {
                        break; // cut: the connection just goes, with no goodbye
                    }
                    if asked_at.elapsed() >= Duration::from_secs(3) {
                        if !answered {
                            seen.lock().unwrap().dropped_for_silence += 1;
                            break; // it never answered: gone, as far as the server can tell
                        }
                        answered = false;
                        asked_at = Instant::now();
                        ws.send(Message::Ping(Vec::new())).ok();
                    }
                }
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => {}
            }
        }
        if viewer {
            *lines.viewer_left.lock().unwrap() = Some(Instant::now());
            lines.viewers.fetch_sub(1, Ordering::SeqCst);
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

/// The far screen as plain dots: three bytes each, red green blue.
pub fn picture_rgb() -> Vec<u8> {
    screen_rgb(false)
}

/// The far screen, with a terminal open on it or not: a black box in the middle, a quarter of the screen
/// across and a quarter down. The middle of each block stays clear of it.
pub fn screen_rgb(terminal: bool) -> Vec<u8> {
    far_screen_rgb(terminal, PICTURE_SIZE)
}

/// The same, at another size.
pub fn far_screen_rgb(terminal: bool, size: (u16, u16)) -> Vec<u8> {
    let (w, h) = (size.0 as usize, size.1 as usize);
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            if terminal && (3 * w / 8..5 * w / 8).contains(&x) && (3 * h / 8..5 * h / 8).contains(&y) {
                rgb.extend_from_slice(&[0, 0, 0]);
            } else {
                rgb.extend_from_slice(&PICTURE_BLOCKS[(y >= h / 2) as usize * 2 + (x >= w / 2) as usize]);
            }
        }
    }
    rgb
}

/// The far screen as a JPEG.
pub fn picture() -> Vec<u8> {
    screen_jpeg(false)
}

/// The far screen as a JPEG, with a terminal open on it or not, made as a Comet makes its stills: in
/// limited range (black at 16, white at 235; BT.601), which a JPEG reader takes as full range.
pub fn screen_jpeg(terminal: bool) -> Vec<u8> {
    far_screen_jpeg(terminal, PICTURE_SIZE)
}

/// The same, at another size.
pub fn far_screen_jpeg(terminal: bool, size: (u16, u16)) -> Vec<u8> {
    let ycbcr: Vec<u8> = far_screen_rgb(terminal, size)
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|dot| {
            let (r, g, b) = (dot[0] as f32, dot[1] as f32, dot[2] as f32);
            let y = 0.299 * r + 0.587 * g + 0.114 * b;
            let (cb, cr) = ((b - y) / 1.772, (r - y) / 1.402);
            [16.0 + y * 219.0 / 255.0, 128.0 + cb * 224.0 / 255.0, 128.0 + cr * 224.0 / 255.0].map(|v| v.round() as u8)
        })
        .collect();
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 95).encode(&ycbcr, size.0, size.1, jpeg_encoder::ColorType::Ycbcr).unwrap();
    jpeg
}
