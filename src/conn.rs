//! Talking to the KVM's server: its certificate, signing in, and the live channel that carries keys.
//!
//! The KVM makes its own certificate, so no authority vouches for it. We remember that certificate's
//! fingerprint the first time we sign in and refuse any other afterwards (trust on first use).

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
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
    pub host: String,
    dir: PathBuf,
    verifier: Arc<Pinned>,
    tls: Arc<ClientConfig>,
    agent: ureq::Agent,
}

impl Kvm {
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
        let want = fs::read_to_string(dir.join(format!("{host}.cert"))).ok().and_then(|t| unhex(&t));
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
        Ok(Kvm { host: host.to_string(), dir, verifier, tls, agent })
    }

    pub fn knows_certificate(&self) -> bool {
        self.verifier.want.is_some()
    }

    /// The certificate seen on the last connection, as a fingerprint to show.
    pub fn seen_certificate(&self) -> Option<String> {
        self.verifier.seen.lock().unwrap().map(|f| hex(&f))
    }

    pub fn remember_certificate(&self) -> Result<(), String> {
        let seen = self.seen_certificate().ok_or("no certificate seen yet")?;
        self.keep(&format!("{}.cert", self.host), &seen)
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

    fn token(&self) -> Result<String, String> {
        let text = fs::read_to_string(self.dir.join(format!("{}.token", self.host)))
            .map_err(|_| format!("not signed in to {0}. Run: kvmdeck login {0}", self.host))?;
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
            Err(ureq::Error::Status(503, _)) => return Err("the KVM has no picture right now".into()),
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
        self.keep(&format!("{}.token", self.host), token)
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

    /// Open the live channel and wait until the server says it is ready for events.
    /// `picture`: ask the KVM to keep its picture running for as long as this channel is open.
    /// Returns the channel and the server's version as it states it.
    pub fn channel(&self, picture: bool) -> Result<(Channel, String), String> {
        let token = self.token()?;
        let address = if self.host.contains(':') { self.host.clone() } else { format!("{}:443", self.host) };
        let tcp = TcpStream::connect(&address).map_err(|e| format!("cannot reach {}: {e}", self.host))?;
        tcp.set_read_timeout(Some(Duration::from_secs(10))).ok();
        tcp.set_nodelay(true).ok();
        let name = ServerName::try_from(self.host.split(':').next().unwrap_or(&self.host).to_string()).map_err(|e| e.to_string())?;
        let session = ClientConnection::new(self.tls.clone(), name).map_err(|e| e.to_string())?;
        let mut request = format!("wss://{}/api/ws?stream={}", self.host, picture as u8).into_client_request().map_err(|e| e.to_string())?;
        request.headers_mut().insert("Cookie", format!("auth_token={token}").parse().map_err(|_| "the kept token is not usable: sign in again")?);
        let (mut socket, _) = tungstenite::client(request, StreamOwned::new(session, tcp)).map_err(|e| match e {
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r)) if matches!(r.status().as_u16(), 401 | 403) => {
                format!("{SIGNED_OUT}. Run: kvmdeck login {}", self.host)
            }
            other => format!("cannot open the live channel: {other}"),
        })?;
        loop {
            match socket.read().map_err(|e| format!("the live channel closed before it was ready: {e}"))? {
                Message::Text(text) => {
                    let event: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
                    if event["event_type"] == "loop" {
                        let v = &event["event"]["version"];
                        return Ok((socket, format!("{}.{}", v["major"], v["minor"])));
                    }
                }
                Message::Close(_) => return Err("the KVM closed the live channel".into()),
                _ => {}
            }
        }
    }
}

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
    for step in steps {
        if stop.load(Ordering::SeqCst) {
            break;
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
