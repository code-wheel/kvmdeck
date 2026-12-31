//! Talking to the KVM's server: its certificate, signing in, and the live channel that carries keys.
//!
//! The KVM makes its own certificate, so no authority vouches for it. We remember that certificate's
//! fingerprint the first time we sign in and refuse any other afterwards (trust on first use).

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring, verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use sha2::{Digest, Sha256};
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

use crate::keys::{message, Step};

/// How every "you are no longer signed in" message begins.
pub const SIGNED_OUT: &str = "the sign-in has run out";

/// How every "the far computer is sending the KVM no picture" message begins, and the reasons there can be.
pub const NO_SIGNAL: &str = "the far computer sends no picture";
/// What a still's 503 means, as far as the KVM says.
pub const NO_PICTURE: &str = "the KVM has no picture right now";
pub const NO_SIGNAL_WHY: &str = "the far computer sends no picture: its screen is asleep, off, or unplugged";

/// What a KVM's account of its video (`/api/streamer`) says about the picture coming in from the far
/// computer: true when it plainly says there is none. A real Comet whose far screen was asleep said
/// `"source": {"online": false, "real_resolution": "no_signal", "resolution": {"height": 0, "width": 0}}`,
/// and every way of getting the picture was up and had nothing to give.
/// A KVM that does not say, or whose video program is not running, counts as not known to be without one.
/// Where it gives the resolution coming in (`real_resolution`, as a Comet does), that decides: a Comet
/// showing its own video says `online` false with a picture coming in (see `uncaptured`).
pub fn no_signal(state: &serde_json::Value) -> bool {
    let source = &state["result"]["streamer"]["source"];
    match source["real_resolution"].as_str() {
        Some(coming_in) => coming_in == "no_signal",
        None => source["online"] == false, // a PiKVM says it with online alone
    }
}

/// Does the KVM say a picture comes in that nothing is capturing? A Comet showing its own video for its web
/// page does: its WebRTC client answers for the video program, with `online` false and the resolution
/// coming in, e.g. `"source": {"online": false, "real_resolution": "2560x1440@60", "resolution":
/// {"height": 0, "width": 0}, ...}` (seen 2026-12-16). Its standard video program then has no stills.
pub fn uncaptured(state: &serde_json::Value) -> bool {
    let source = &state["result"]["streamer"]["source"];
    source["online"] == false && source["real_resolution"].as_str().is_some_and(|coming_in| coming_in != "no_signal")
}

type Fingerprint = [u8; 32];
pub type Channel = WebSocket<StreamOwned<ClientConnection, TcpStream>>;

/// Accepts the remembered certificate only; with none remembered, accepts and notes the one it sees.
/// The server must still prove it holds that certificate's key (the signature checks are the normal ones).
#[derive(Debug)]
struct Pinned {
    want: Option<Fingerprint>,
    seen: Mutex<Option<Fingerprint>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let got: Fingerprint = Sha256::digest(cert.as_ref()).into();
        *self.seen.lock().unwrap() = Some(got);
        match self.want {
            Some(want) if want != got => Err(rustls::Error::General("the KVM's certificate is not the one remembered".into())),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }
    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Fingerprint> {
    let text = text.trim();
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// What we keep for one KVM: its certificate's fingerprint and our session token. Never the password.
pub struct Kvm {
    /// Where to reach it: the name or address as typed.
    pub host: String,
    /// The name its sign-in is kept under. That is `host`, unless this KVM was signed in to under another
    /// name and was recognised here by its certificate.
    filed: String,
    /// For a KVM with no sign-in while others have one: a line about those, to go with "not known yet".
    others: String,
    dir: PathBuf,
    verifier: Arc<Pinned>,
    tls: Arc<ClientConfig>,
    agent: ureq::Agent,
}

/// The sign-ins kept under other names: each name and its KVM's certificate.
/// A name that still has its token comes before one that does not, so the same one is chosen every time.
fn other_sign_ins(dir: &std::path::Path) -> Vec<(String, Fingerprint)> {
    let mut found: Vec<(String, Fingerprint)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|file| {
            let name = file.file_name().to_str()?.strip_suffix(".cert")?.to_string();
            Some((name, unhex(&fs::read_to_string(file.path()).ok()?)?))
        })
        .collect();
    found.sort_by_key(|(name, _)| (!dir.join(format!("{name}.token")).exists(), name.clone()));
    found
}

impl Kvm {
    /// The KVM at `host`, with whatever is kept for it.
    ///
    /// A sign-in belongs to the KVM, not to the name typed: one KVM can be reached by a short name, a long
    /// name and an address. So when nothing is kept under this name but there are sign-ins under others,
    /// we look at the certificate the KVM here presents. If it is one of those (and the KVM proves it holds
    /// that certificate's key, as on every connection), it is that KVM and its sign-in is used, on
    /// connections that accept that certificate only. Looking sends no password, no token and no key.
    /// With no sign-in kept at all there is nothing to compare with, and nothing is sent.
    pub fn open(host: &str) -> Result<Kvm, String> {
        if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c)) {
            return Err(format!("{host:?} does not look like a host name or address"));
        }
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .ok_or("no HOME to keep settings in")?;
        let dir = base.join("kvmdeck");
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
        if let Some(want) = fs::read_to_string(dir.join(format!("{host}.cert"))).ok().and_then(|t| unhex(&t)) {
            return Kvm::with(host, host, Some(want), dir);
        }
        let others = other_sign_ins(&dir);
        let mut kvm = Kvm::with(host, host, None, dir.clone())?;
        if others.is_empty() {
            return Ok(kvm);
        }
        let names = others.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", ");
        match kvm.present_certificate() {
            Ok(seen) => match others.iter().find(|(_, known)| hex(known) == seen) {
                Some((name, known)) => {
                    eprintln!("kvmdeck: {host} is the KVM you signed in to as {name} (it presents the same certificate): using that sign-in");
                    Kvm::with(host, name, Some(*known), dir)
                }
                None => {
                    kvm.others = format!("\n  (You have a sign-in for {names}. {host} presents a different certificate, so it is not the same KVM.)");
                    Ok(kvm)
                }
            },
            Err(_) => {
                kvm.others = format!("\n  (You have a sign-in for {names}. {host} could not be reached to see whether it is the same KVM.)");
                Ok(kvm)
            }
        }
    }

    /// `host`: where to reach it. `filed`: the name its sign-in is kept under. `want`: the only certificate to accept.
    fn with(host: &str, filed: &str, want: Option<Fingerprint>, dir: PathBuf) -> Result<Kvm, String> {
        // ring is marked deprecated in rustls only for lacking post-quantum key exchange, which this KVM does not offer.
        // It builds with no C toolchain. ROADMAP.md lists the move to the newer provider.
        #[allow(deprecated)]
        let provider = Arc::new(ring::default_provider());
        let verifier = Arc::new(Pinned { want, seen: Mutex::new(None), provider: provider.clone() });
        let tls = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(verifier.clone())
            .with_no_client_auth();
        let tls = Arc::new(tls);
        // One agent for the life of the program, so requests share a connection and its handshake.
        let agent = ureq::AgentBuilder::new().tls_config(tls.clone()).timeout(Duration::from_secs(10)).build();
        Ok(Kvm { host: host.to_string(), filed: filed.to_string(), others: String::new(), dir, verifier, tls, agent })
    }

    pub fn knows_certificate(&self) -> bool {
        self.verifier.want.is_some()
    }

    /// What to say when asked to use a KVM that has no sign-in.
    pub fn not_known(&self) -> String {
        format!("{0} is not known yet. Run: kvmdeck login {0}{1}", self.host, self.others)
    }

    /// The certificate seen on the last connection, as a fingerprint to show.
    pub fn seen_certificate(&self) -> Option<String> {
        self.verifier.seen.lock().unwrap().map(|f| hex(&f))
    }

    pub fn remember_certificate(&self) -> Result<(), String> {
        let seen = self.seen_certificate().ok_or("no certificate seen yet")?;
        self.keep(&format!("{}.cert", self.filed), &seen)
    }

    fn keep(&self, name: &str, text: &str) -> Result<(), String> {
        let path = self.dir.join(name);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        file.write_all(text.as_bytes()).map_err(|e| e.to_string())
    }

    /// How to start the clipboard helper on the computer behind this KVM, if that has been set up.
    pub fn clipboard(&self) -> Option<String> {
        fs::read_to_string(self.dir.join(format!("{}.clipboard", self.filed))).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
    }

    /// Remember how to start the clipboard helper for this KVM.
    pub fn set_clipboard(&self, command: &str) -> Result<(), String> {
        self.keep(&format!("{}.clipboard", self.filed), command)
    }

    /// Is the clipboard to be shared when a window opens? Yes once it is set up, until it is switched off.
    pub fn shares_clipboard(&self) -> bool {
        self.clipboard().is_some() && !self.dir.join(format!("{}.clipboard-off", self.filed)).exists()
    }

    /// Switch the sharing on or off, and remember it. How to start the helper is kept either way.
    pub fn share_clipboard(&self, on: bool) -> Result<(), String> {
        let name = format!("{}.clipboard-off", self.filed);
        if !on {
            return self.keep(&name, "off\n");
        }
        match fs::remove_file(self.dir.join(&name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("cannot remove {name}: {e}")),
            _ => Ok(()),
        }
    }

    fn token(&self) -> Result<String, String> {
        let text = fs::read_to_string(self.dir.join(format!("{}.token", self.filed)))
            .map_err(|_| format!("not signed in to {0}. Run: kvmdeck login {0}{1}", self.host, self.others))?;
        Ok(text.trim().to_string())
    }

    fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    /// One still picture of the far screen, as the JPEG the KVM hands out.
    pub fn snapshot(&self) -> Result<Vec<u8>, String> {
        let url = format!("https://{}/api/streamer/snapshot", self.host);
        let reply = match self.agent().get(&url).set("Cookie", &format!("auth_token={}", self.token()?)).call() {
            Ok(reply) => reply,
            Err(ureq::Error::Status(401 | 403, _)) => return Err(format!("{SIGNED_OUT}. Run: kvmdeck login {}", self.host)),
            Err(ureq::Error::Status(503, _)) => return Err(NO_PICTURE.into()),
            Err(ureq::Error::Status(code, _)) => return Err(format!("the KVM answered {code} when asked for a picture")),
            Err(e) => return Err(format!("cannot reach {}: {e}", self.host)),
        };
        let mut bytes = Vec::new();
        reply.into_reader().take(64 << 20).read_to_end(&mut bytes).map_err(|e| format!("the picture did not arrive whole: {e}"))?;
        Ok(bytes)
    }

    /// Sign in. The password goes to the KVM and nowhere else; we keep the session token it gives back.
    pub fn login(&self, user: &str, password: &str) -> Result<(), String> {
        let url = format!("https://{}/api/auth/login", self.host);
        let reply = match self.agent().post(&url).send_form(&[("user", user), ("passwd", password), ("expire", "0")]) {
            Ok(reply) => reply,
            Err(ureq::Error::Status(403, _)) => {
                return Err(format!(
                    "the KVM refused that password for the user \"{user}\".\n  It is the password you type on the KVM's own web page (that page signs in as \"admin\" too).\n  If the KVM asks for a 6-digit code, type it right after the password, with no space.\n  To see what you type, add --show-password. Go gently: too many wrong tries lock the sign-in for a while."
                ))
            }
            Err(ureq::Error::Status(429, _)) => return Err("too many tries: the KVM asks you to wait before the next one".into()),
            Err(ureq::Error::Status(code, _)) => return Err(format!("the KVM answered {code} to the sign-in")),
            Err(e) => return Err(format!("cannot reach {}: {e}", self.host)),
        };
        let text = reply.into_string().map_err(|e| format!("cannot read the sign-in answer: {e}"))?;
        let body: serde_json::Value = serde_json::from_str(&text).map_err(|_| "the sign-in answer was not JSON")?;
        let result = &body["result"];
        if result["two_step_required"] == true {
            return Err("this KVM asks for a second sign-in step, which kvmdeck cannot do yet".into());
        }
        let token = result["token"].as_str().ok_or("the sign-in answer held no token")?;
        self.keep(&format!("{}.token", self.filed), token)
    }

    /// Put a GL.iNet KVM into the state where the standard video routes work. Two things, both read in its
    /// open server code and both done by its own web page before it uses these routes:
    ///
    /// - `gl_webrtc=false`: by default it runs its own video pipeline for its web page, and while that is on
    ///   the standard video program is not running at all: no H.264 route, no run of JPEGs.
    /// - `video_format=0`: it can be left encoding H.265, and then the H.264 route stays silent.
    ///
    /// A KVM that knows neither setting ignores them, so the answer is not checked. (A sign-in that ran out
    /// shows up on the very next request.)
    ///
    /// The steps and their order are the page's own: the pipeline switch, then the format, then a wait
    /// until the KVM says its video program is up.
    pub fn use_the_standard_video(&self) -> Result<(), String> {
        self.token()?;
        self.set_param("gl_webrtc=false").ok();
        self.set_param("video_format=0").ok();
        let until = Instant::now() + Duration::from_secs(6);
        while Instant::now() < until {
            match self.streamer_state() {
                // Not running, or still the Comet's own video answering for it.
                Ok(state) if state["result"]["streamer"].is_null() || uncaptured(&state) => std::thread::sleep(Duration::from_millis(250)),
                _ => break, // up, or a KVM that does not tell: either way, go on
            }
        }
        Ok(())
    }

    /// Change one setting of the KVM's video (`name=value`). Returns the KVM's answer as a status number.
    pub fn set_param(&self, setting: &str) -> Result<u16, String> {
        let url = format!("https://{}/api/streamer/set_params?{setting}", self.host);
        match self.agent().post(&url).set("Cookie", &format!("auth_token={}", self.token()?)).call() {
            Ok(reply) => Ok(reply.status()),
            Err(ureq::Error::Status(code, _)) => Ok(code),
            Err(e) => Err(format!("cannot reach {}: {e}", self.host)),
        }
    }

    /// Have the KVM start its video program afresh. A stream started afresh begins with its header.
    pub fn restart_video(&self) -> Result<u16, String> {
        let url = format!("https://{}/api/streamer/reset", self.host);
        match self.agent().post(&url).set("Cookie", &format!("auth_token={}", self.token()?)).call() {
            Ok(reply) => Ok(reply.status()),
            Err(ureq::Error::Status(code, _)) => Ok(code),
            Err(e) => Err(format!("cannot reach {}: {e}", self.host)),
        }
    }

    /// Let another computer of yours use this sign-in: copy the remembered certificate and the session token
    /// there over ssh, into kvmdeck's own settings folder. The password is not involved; we never had it.
    pub fn share_login(&self, target: &str) -> Result<(), String> {
        let target = crate::share::ssh_address(target)?;
        let cert = fs::read_to_string(self.dir.join(format!("{}.cert", self.filed))).map_err(|_| self.not_known())?;
        let token = self.token()?;
        let plain = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric());
        if !plain(cert.trim()) || !plain(&token) || self.host.contains(['[', ']']) {
            return Err("this sign-in is not in a form that can be passed on".into());
        }
        // The two lines go in on standard input, never on a command line where others could see them.
        let there = format!(
            "umask 077; d=\"$HOME/.config/kvmdeck\"; mkdir -p \"$d\" && IFS= read -r cert && IFS= read -r token && printf %s \"$cert\" > \"$d/{0}.cert\" && printf %s \"$token\" > \"$d/{0}.token\" && echo kept",
            self.host
        );
        let ssh = std::env::var("KVMDECK_SSH").unwrap_or_else(|_| "ssh".to_string());
        let mut child = std::process::Command::new(&ssh)
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=5", target, &there])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run {ssh}: {e}"))?;
        child.stdin.take().unwrap().write_all(format!("{}\n{token}\n", cert.trim()).as_bytes()).ok();
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if String::from_utf8_lossy(&out.stdout).trim() == "kept" {
            Ok(())
        } else {
            let said = String::from_utf8_lossy(&out.stderr);
            Err(format!("could not pass the sign-in to {target}: {}", said.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("ssh gave no reason")))
        }
    }

    /// What the KVM says about its video right now, as it gives it.
    pub fn streamer_state(&self) -> Result<serde_json::Value, String> {
        let url = format!("https://{}/api/streamer", self.host);
        let reply = match self.agent().get(&url).set("Cookie", &format!("auth_token={}", self.token()?)).call() {
            Ok(reply) => reply,
            Err(ureq::Error::Status(401 | 403, _)) => return Err(format!("{SIGNED_OUT}. Run: kvmdeck login {}", self.host)),
            Err(ureq::Error::Status(code, _)) => return Err(format!("the KVM answered {code} when asked about its video")),
            Err(e) => return Err(format!("cannot reach {}: {e}", self.host)),
        };
        let text = reply.into_string().map_err(|e| format!("cannot read what the KVM says about its video: {e}"))?;
        serde_json::from_str(&text).map_err(|_| "what the KVM says about its video is not JSON".to_string())
    }

    /// Does the KVM say, right now, that the far computer is sending it no picture?
    pub fn far_computer_silent(&self) -> Result<bool, String> {
        self.streamer_state().map(|state| no_signal(&state))
    }

    /// The KVM's live picture: one JPEG after another over one long connection.
    pub fn live_pictures(&self) -> Result<LivePictures, String> {
        self.use_the_standard_video()?;
        // Its own agent: no limit on how long the whole answer may take (it never ends), only on how long
        // the KVM may stay silent.
        let agent =
            ureq::AgentBuilder::new().tls_config(self.tls.clone()).timeout_connect(Duration::from_secs(10)).timeout_read(Duration::from_secs(10)).build();
        let url = format!("https://{}/streamer/stream", self.host);
        let reply = match agent.get(&url).set("Cookie", &format!("auth_token={}", self.token()?)).call() {
            Ok(reply) => reply,
            Err(ureq::Error::Status(401 | 403, _)) => return Err(format!("{SIGNED_OUT}. Run: kvmdeck login {}", self.host)),
            Err(ureq::Error::Status(code, _)) => return Err(format!("the KVM answered {code} when asked for its live picture")),
            Err(e) => return Err(format!("cannot reach {}: {e}", self.host)),
        };
        if !reply.content_type().starts_with("multipart/") {
            return Err(format!("the KVM's live picture came as {:?}, not as a run of pictures", reply.content_type()));
        }
        Ok(LivePictures { from: BufReader::with_capacity(256 << 10, reply.into_reader()) })
    }

    /// Connect without signing in and say which certificate the KVM presents.
    /// Fails if a different one is remembered: that is the point of remembering it.
    pub fn present_certificate(&self) -> Result<String, String> {
        match self.agent().get(&format!("https://{}/api/auth/check", self.host)).call() {
            Ok(_) | Err(ureq::Error::Status(..)) => self.seen_certificate().ok_or("no certificate was presented".into()),
            Err(e) => Err(format!("cannot reach {}: {e}", self.host)),
        }
    }

    /// Is the kept token still good?
    pub fn check(&self) -> Result<bool, String> {
        let url = format!("https://{}/api/auth/check", self.host);
        match self.agent().get(&url).set("Cookie", &format!("auth_token={}", self.token()?)).call() {
            Ok(_) => Ok(true),
            Err(ureq::Error::Status(401 | 403, _)) => Ok(false),
            Err(ureq::Error::Status(code, _)) => Err(format!("the KVM answered {code}")),
            Err(e) => Err(format!("cannot reach {}: {e}", self.host)),
        }
    }

    /// Open a WebSocket to the KVM at `path`, signed in with the kept token.
    fn socket(&self, path: &str) -> Result<Channel, String> {
        let token = self.token()?;
        let address = if self.host.contains(':') { self.host.clone() } else { format!("{}:443", self.host) };
        // A name can stand for several addresses (an old and a new kind, say), and not all need be reachable.
        let mut tcp = Err(format!("cannot find {}", self.host));
        for to in address.to_socket_addrs().into_iter().flatten() {
            tcp = TcpStream::connect_timeout(&to, Duration::from_secs(5)).map_err(|e| format!("cannot reach {}: {e}", self.host));
            if tcp.is_ok() {
                break;
            }
        }
        let tcp = tcp?;
        tcp.set_read_timeout(Some(Duration::from_secs(10))).ok();
        tcp.set_nodelay(true).ok();
        let name = ServerName::try_from(self.host.split(':').next().unwrap_or(&self.host).to_string()).map_err(|e| e.to_string())?;
        let session = ClientConnection::new(self.tls.clone(), name).map_err(|e| e.to_string())?;
        let mut request = format!("wss://{}{path}", self.host).into_client_request().map_err(|e| e.to_string())?;
        request.headers_mut().insert("Cookie", format!("auth_token={token}").parse().map_err(|_| "the kept token is not usable: sign in again")?);
        let (socket, _) = tungstenite::client(request, StreamOwned::new(session, tcp)).map_err(|e| match e {
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r)) if matches!(r.status().as_u16(), 401 | 403) => {
                format!("{SIGNED_OUT}. Run: kvmdeck login {}", self.host)
            }
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r)) => format!("the KVM answered {} at {path}", r.status().as_u16()),
            other => format!("cannot open {path}: {other}"),
        })?;
        Ok(socket)
    }

    /// Open the live channel and wait until the server says it is ready for events.
    /// `picture`: ask the KVM to keep its picture running for as long as this channel is open.
    /// Returns the channel and the server's version as it states it.
    pub fn channel(&self, picture: bool) -> Result<(Channel, String), String> {
        let mut socket = self.socket(&format!("/api/ws?stream={}", picture as u8))?;
        loop {
            match socket.read().map_err(|e| format!("the live channel closed before it was ready: {e}"))? {
                Message::Text(text) => {
                    let event: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
                    if event["event_type"] == "loop" {
                        let v = &event["event"]["version"];
                        // Every use of the KVM says the sign-in is in use, so a sign-in in use does not run out.
                        socket.send(still_here()).map_err(|e| format!("the live channel broke as it opened: {e}"))?;
                        return Ok((socket, format!("{}.{}", v["major"], v["minor"])));
                    }
                }
                Message::Close(_) => return Err("the KVM closed the live channel".into()),
                _ => {}
            }
        }
    }

    /// One still of the far screen, got the way a viewer gets it. A KVM's still is the latest picture of its
    /// video program (uStreamer), and that runs only while some viewer asks for the picture: with nobody
    /// watching it is off, and every still is "no picture" (read in a Comet's server code, and seen on one).
    /// So this opens the live channel asking for the picture, and holds it while it waits for the program. A
    /// GL.iNet KVM showing its own video for its web page keeps the program off whoever asks: when it says a
    /// picture comes in that nothing captures, this switches it to its standard video for the look, and back
    /// after. It never switches just to find out that no picture comes in.
    /// Returns the KVM's JPEG, and whether it switched.
    pub fn still_as_a_viewer(&self) -> Result<(Vec<u8>, bool), String> {
        let (mut channel, _) = self.channel(true)?;
        channel.get_mut().sock.set_read_timeout(Some(Duration::from_millis(100))).ok();
        let mut switched = false;
        let still = self.still_while_watching(&mut channel, &mut switched);
        if switched {
            self.set_param("gl_webrtc=true").ok(); // back as it was, for its web page
        }
        channel.close(None).ok();
        channel.flush().ok();
        still.map(|jpeg| (jpeg, switched))
    }

    fn still_while_watching(&self, channel: &mut Channel, switched: &mut bool) -> Result<Vec<u8>, String> {
        // Asked for by a viewer, a KVM's video program has a still within a second (a Comet's did, at 0.8s).
        // Before deciding why there is none, give it a moment to start and to know what comes in.
        let mut since = Instant::now();
        loop {
            let why = match self.snapshot() {
                Ok(jpeg) => return Ok(jpeg),
                Err(why) if why != NO_PICTURE => return Err(why),
                Err(why) => why,
            };
            let waited = since.elapsed();
            if waited >= Duration::from_millis(1500) {
                let state = self.streamer_state().unwrap_or_default();
                if no_signal(&state) {
                    return Err(NO_SIGNAL_WHY.into());
                }
                if !*switched && uncaptured(&state) {
                    // A Comet showing its own video for its web page: switch to the standard video. Its first
                    // still came 2.1s after the switch (2026-12-16).
                    *switched = true;
                    if let Ok(401 | 403) = self.set_param("gl_webrtc=false") {
                        return Err(format!("{SIGNED_OUT}. Run: kvmdeck login {}", self.host));
                    }
                    since = Instant::now();
                    continue;
                }
                if waited >= Duration::from_secs(if *switched { 15 } else { 6 }) {
                    return Err(why);
                }
            }
            drain(channel)?;
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Keep the sign-in from running out: open the live channel (which says the sign-in is in use) and wait
    /// for the KVM's answer to that. Sends no key. Returns the server's version as it states it.
    pub fn keep_signed_in(&self) -> Result<String, String> {
        let (mut socket, version) = self.channel(false)?;
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            match socket.read() {
                Ok(Message::Binary(answer)) if answer.first() == Some(&HEARD) => break,
                Ok(Message::Close(_)) => return Err("the KVM closed the live channel before it answered".into()),
                Ok(_) => {}
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => return Err(format!("the live channel broke before the KVM answered: {e}")),
            }
            if Instant::now() >= until {
                return Err("the KVM did not answer within 10 seconds".into());
            }
        }
        socket.close(None).ok();
        socket.flush().ok();
        Ok(version)
    }

    /// The KVM's H.264 video, over its own route for it (`/api/media/ws`). It first says what it can send;
    /// we ask it to start, and then frames come one message each.
    pub fn video(&self) -> Result<Video, String> {
        self.use_the_standard_video()?;
        let mut socket = self.socket("/api/media/ws")?;
        loop {
            match socket.read().map_err(|e| format!("the KVM's video route closed before it was ready: {e}"))? {
                Message::Text(text) => {
                    let event: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
                    if event["event_type"] == "media" {
                        if !event["event"]["video"]["h264"].is_object() {
                            return Err("the KVM has no H.264 video to give".into());
                        }
                        break;
                    }
                }
                Message::Close(_) => return Err("the KVM closed its video route".into()),
                _ => {}
            }
        }
        let start = serde_json::json!({ "event_type": "start", "event": { "type": "video", "format": "h264" } }).to_string();
        socket.send(Message::Text(start)).map_err(|e| format!("cannot ask the KVM to start its video: {e}"))?;
        // Short waits from here on, so a video that has gone quiet is noticed and checked on.
        socket.get_mut().sock.set_read_timeout(Some(Duration::from_secs(1))).ok();
        Ok(Video { socket, unanswered: 0 })
    }
}

/// Read and drop what the KVM has sent on the live channel, so it never waits on us. Stops when nothing more
/// has come within the channel's read timeout.
fn drain(channel: &mut Channel) -> Result<(), String> {
    loop {
        match channel.read() {
            Ok(Message::Close(_)) => return Err("the KVM closed the live channel".into()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Ok(()),
            Err(e) => return Err(format!("the live channel broke: {e}")),
        }
    }
}

/// H.264 video from the KVM: one frame a message.
pub struct Video {
    socket: Channel,
    /// How many "are you there" in a row the KVM has left unanswered.
    unanswered: u32,
}

/// What one message on the video route holds: a frame (is it a key frame, and its bytes), or something else.
fn video_frame(message: &[u8]) -> Option<(bool, &[u8])> {
    match message {
        [1, key, frame @ ..] if !frame.is_empty() => Some((*key != 0, frame)),
        _ => None,
    }
}

impl Video {
    /// The next frame: whether it is a key frame (one that needs no earlier frame), and its bytes.
    /// None when a second has passed with no frame. That is normal: a screen that does not change may send
    /// nothing. Each such second we ask the KVM whether it is still there, and it is an error only when it
    /// stops answering.
    pub fn next_frame(&mut self) -> Result<Option<(bool, Vec<u8>)>, String> {
        loop {
            match self.socket.read() {
                Ok(Message::Binary(message)) => {
                    self.unanswered = 0; // a frame, or the answer to our "are you there"
                    if let Some((key, frame)) = video_frame(&message) {
                        return Ok(Some((key, frame.to_vec())));
                    }
                }
                Ok(Message::Close(_)) => return Err("the KVM closed its video route".into()),
                Ok(_) => {}
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    self.unanswered += 1;
                    if self.unanswered > 5 || self.socket.send(Message::Binary(vec![0])).is_err() {
                        return Err("the KVM's video route stopped answering".into());
                    }
                    return Ok(None);
                }
                Err(e) => return Err(format!("the KVM's video stopped: {e}")),
            }
        }
    }

    /// Whether the KVM is answering on this route. After a quiet second one "are you there" is always still
    /// out, the one just sent; more than that, and it has left one unanswered.
    pub fn is_answering(&self) -> bool {
        self.unanswered <= 1
    }

    /// Ask for a key frame: a frame that can be shown without the ones before it.
    pub fn ask_for_key_frame(&mut self) {
        self.socket.send(Message::Binary(vec![1])).ok();
    }
}

/// "Still here" on the live channel: the server's own ping, one byte (0). It answers with one byte, [`HEARD`].
///
/// A Comet ends a sign-in a set time after it was made, whatever time the sign-in asked for (12 hours,
/// its `auth.expire`, unless set otherwise), and keeps sign-ins only in memory, so a restart ends them all.
/// When it hears this with less than half that time left, it starts the full time again. Read in its open
/// server code (`refresh_token_expiry`, reached only from this ping); nothing else renews a sign-in, the
/// sign-in check included. So every channel says it once as it opens, the window every few minutes, and
/// `kvmdeck keep` ([`Kvm::keep_signed_in`]) on its own. A PiKVM answers it too, and its sign-ins last as long as asked.
pub fn still_here() -> Message {
    Message::Binary(vec![0])
}

/// The server's answer to [`still_here`].
pub const HEARD: u8 = 255;

/// The server wipes its waiting key events whenever a session closes, so we wait this long after the last
/// one before closing ours. (Read in the server's code: its clear on session open and close.)
pub const LINGER: Duration = Duration::from_millis(150);

/// Sleep, but wake early when asked to stop.
fn pause(time: Duration, stop: &AtomicBool) {
    let until = Instant::now() + time;
    while !stop.load(Ordering::SeqCst) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(Duration::from_millis(10)));
    }
}

/// A run of pictures from the KVM (motion JPEG): each comes with a few header lines that say how long it is.
pub struct LivePictures {
    from: BufReader<Box<dyn Read + Send + Sync>>,
}

impl LivePictures {
    /// The next picture, as the JPEG the KVM sent. Waits for it.
    pub fn next_picture(&mut self) -> Result<Vec<u8>, String> {
        next_part(&mut self.from)
    }
}

/// Read one part of a "multipart" answer: header lines, a blank line, then as many bytes as the headers said.
fn next_part(from: &mut impl BufRead) -> Result<Vec<u8>, String> {
    let mut length: Option<usize> = None;
    let mut in_headers = false;
    loop {
        let mut line = String::new();
        if from.read_line(&mut line).map_err(|e| format!("the live picture stopped: {e}"))? == 0 {
            return Err("the KVM ended the live picture".into());
        }
        let line = line.trim_end();
        if line.is_empty() {
            if in_headers {
                break; // the blank line that ends the headers
            }
            continue; // the blank line after the picture before
        }
        if line.starts_with("--") {
            continue; // the line that separates one picture from the next
        }
        in_headers = true;
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().ok();
            }
        }
    }
    let length = length.ok_or("the live picture does not say how long each picture is")?;
    if length == 0 || length > 64 << 20 {
        return Err(format!("the live picture claims a picture of {length} bytes"));
    }
    let mut picture = vec![0; length];
    from.read_exact(&mut picture).map_err(|e| format!("the live picture stopped part-way: {e}"))?;
    Ok(picture)
}

/// Make reads on the channel give up after a few milliseconds, so one thread can both send and listen.
pub fn quick_reads(socket: &mut Channel) {
    socket.get_mut().sock.set_read_timeout(Some(Duration::from_millis(4))).ok();
}

/// Send steps down the channel: each key is held for `hold`, with `gap` before the next one.
/// Asked to stop part-way, it sends no more and lets go of every key it has down.
/// Returns how many of the steps were sent.
pub fn send_steps(socket: &mut Channel, steps: &[Step], hold: Duration, gap: Duration, stop: &AtomicBool) -> Result<usize, String> {
    let mut down: Vec<&'static str> = Vec::new();
    let mut sent = 0;
    // A long text takes a while, and the server asks "are you there" as it goes. One that gets no answer
    // closes the channel. So listen for a moment now and then.
    quick_reads(socket);
    let mut listened = Instant::now();
    for step in steps {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        if listened.elapsed() >= Duration::from_millis(500) {
            listened = Instant::now();
            if let Ok(Message::Close(_)) = socket.read() {
                return Err("the KVM closed the live channel part-way".into());
            }
        }
        socket.send(Message::Text(message(*step))).map_err(|e| format!("the live channel broke while sending {}: {e}", step.0))?;
        sent += 1;
        if step.1 {
            down.push(step.0);
        } else {
            down.retain(|key| *key != step.0);
        }
        pause(if step.1 { hold } else { gap }, stop);
    }
    for key in down.iter().rev() {
        socket.send(Message::Text(message((key, false)))).map_err(|e| format!("the live channel broke while letting go of {key}: {e}"))?;
    }
    std::thread::sleep(LINGER);
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fingerprint_survives_being_written_and_read() {
        let f: Fingerprint = Sha256::digest(b"some certificate").into();
        assert_eq!(unhex(&hex(&f)), Some(f));
        assert_eq!(unhex(&format!("{}\n", hex(&f))), Some(f));
    }

    #[test]
    fn a_video_message_is_a_frame_only_when_it_says_so() {
        assert_eq!(video_frame(&[1, 1, 0, 0, 0, 1, 0x67]), Some((true, &[0, 0, 0, 1, 0x67][..])), "a key frame");
        assert_eq!(video_frame(&[1, 0, 9, 9]), Some((false, &[9, 9][..])), "a frame that builds on the one before");
        assert_eq!(video_frame(&[255]), None, "the answer to 'are you there' is not a frame");
        assert_eq!(video_frame(&[1, 1]), None, "a frame with nothing in it is not a frame");
        assert_eq!(video_frame(&[2, 1, 5]), None);
        assert_eq!(video_frame(&[]), None);
    }

    #[test]
    fn pictures_are_cut_out_of_the_live_run_by_their_stated_length() {
        // The shape uStreamer sends: a separator line, header lines, a blank line, the bytes, a line end.
        let mut run: &[u8] = b"--boundarydonotcross\r\nContent-Type: image/jpeg\r\nContent-Length: 5\r\nX-Timestamp: 1.5\r\n\r\nAB\r\nC\r\n--boundarydonotcross\r\ncontent-length: 3\r\n\r\nxyz\r\n--boundarydonotcross\r\n";
        assert_eq!(next_part(&mut run).unwrap(), b"AB\r\nC", "bytes that look like line ends belong to the picture");
        assert_eq!(next_part(&mut run).unwrap(), b"xyz", "the header's name may be written small");
        assert!(next_part(&mut run).unwrap_err().contains("ended"), "when the run ends, say so");
    }

    #[test]
    fn a_live_run_that_cannot_be_trusted_is_refused() {
        let mut no_length: &[u8] = b"--b\r\nContent-Type: image/jpeg\r\n\r\nABC";
        assert!(next_part(&mut no_length).unwrap_err().contains("how long"));
        let mut too_long: &[u8] = b"--b\r\nContent-Length: 99999999999\r\n\r\nABC";
        assert!(next_part(&mut too_long).is_err());
        let mut cut_short: &[u8] = b"--b\r\nContent-Length: 10\r\n\r\nABC";
        assert!(next_part(&mut cut_short).unwrap_err().contains("part-way"));
    }

    #[test]
    fn only_a_kvm_that_plainly_says_so_counts_as_getting_no_picture() {
        let state = |source: &str| serde_json::from_str::<serde_json::Value>(&format!(r#"{{"ok":true,"result":{{"streamer":{source}}}}}"#)).unwrap();
        // What a real Comet said with the far screen asleep.
        assert!(no_signal(&state(r#"{"source":{"online":false,"real_resolution":"no_signal","resolution":{"height":0,"width":0}}}"#)));
        assert!(no_signal(&state(r#"{"source":{"online":false,"resolution":{"height":720,"width":1280}}}"#)), "a PiKVM says it with online alone");
        assert!(!no_signal(&state(r#"{"source":{"online":true,"resolution":{"height":1080,"width":1920}}}"#)));
        assert!(!no_signal(&state("null")), "a video program that is not running says nothing about the far computer");
        assert!(!no_signal(&state(r#"{"h264":{"online":true}}"#)), "a KVM that does not say is not taken to have none");
        assert!(!no_signal(&serde_json::Value::Null));
        // What a real Comet said showing its own video, its far screen awake: not "no picture".
        let own_video = state(
            r#"{"source":{"captured_fps":0,"desired_fps":0,"online":false,"real_resolution":"2560x1440@60","resolution":{"height":0,"width":0}},"hdmi":{"out_signal":false,"signal":false},"encoder":{"quality":0,"type":"H264"}}"#,
        );
        assert!(!no_signal(&own_video), "a picture comes in: the KVM is only not capturing it");
        assert!(uncaptured(&own_video));
        let standard = state(r#"{"source":{"online":true,"real_resolution":"2560x1440@60","resolution":{"height":1080,"width":1920}},"h264":{},"sinks":{}}"#);
        assert!(!no_signal(&standard) && !uncaptured(&standard));
        let asleep = state(r#"{"source":{"online":false,"real_resolution":"no_signal","resolution":{"height":0,"width":0}}}"#);
        assert!(!uncaptured(&asleep), "nothing comes in, so there is nothing to capture");
        assert!(!uncaptured(&state(r#"{"source":{"online":false,"resolution":{"height":720,"width":1280}}}"#)), "a PiKVM never says it");
    }

    #[test]
    fn a_damaged_fingerprint_is_not_trusted() {
        assert_eq!(unhex("abcd"), None);
        assert_eq!(unhex(&"zz".repeat(32)), None);
    }

    #[test]
    fn a_host_that_could_reach_outside_the_settings_folder_is_refused() {
        for bad in ["../etc", "a/b", "", "host name"] {
            assert!(Kvm::open(bad).is_err(), "{bad:?} was accepted");
        }
    }
}
