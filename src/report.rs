//! `kvmdeck report`: look at how a KVM's picture behaves for real and say it in a few lines.
//!
//! It asks for the standard video, the way the window does, then tries each way of getting the picture for a
//! few seconds and writes down what came: how many frames, what kind, whether the built-in decoder could
//! read them. With `--type-it` it also types the report on the far computer, through the KVM's keyboard, into
//! whatever has the keyboard there. That is the way to hand a report to someone at the far computer when
//! nothing can be copied across.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tungstenite::Message;

use crate::conn::{self, Channel, Kvm};
use crate::probe;

/// Holds the live channel open while the report is busy elsewhere: a thread that does nothing but listen,
/// so the server's "are you there" checks are answered. A server that gets no answer closes the channel,
/// and with it stops its video. `hand_back` gives the channel back (None if the server closed it anyway).
struct Keeper {
    done: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<Option<Channel>>,
}

impl Keeper {
    fn hold(mut channel: Channel) -> Keeper {
        conn::quick_reads(&mut channel);
        let done = Arc::new(AtomicBool::new(false));
        let stop = done.clone();
        let thread = std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match channel.read() {
                    Ok(Message::Close(_)) => return None,
                    Ok(_) => {}
                    Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                        channel.flush().ok(); // lets the answer to an "are you there" out
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => return None,
                }
            }
            Some(channel)
        });
        Keeper { done, thread }
    }

    fn hand_back(self) -> Option<Channel> {
        self.done.store(true, Ordering::SeqCst);
        self.thread.join().ok().flatten()
    }
}

fn answer(code: Result<u16, String>) -> String {
    match code {
        Ok(code) => code.to_string(),
        Err(why) => why,
    }
}

/// A JSON value on one short line.
fn short(value: &serde_json::Value, most: usize) -> String {
    let text = if value.is_null() { "none".to_string() } else { value.to_string() };
    if text.chars().count() > most {
        format!("{}...", text.chars().take(most).collect::<String>())
    } else {
        text
    }
}

/// The H.264 route for a few seconds: how many frames, what kind, and whether the built-in decoder reads them.
fn video_route(kvm: &Kvm, stop: &AtomicBool) -> String {
    let mut video = match kvm.video() {
        Ok(video) => video,
        Err(why) => return why,
    };
    let (began, mut frames, mut keys, mut bytes) = (Instant::now(), 0, 0, 0usize);
    let (mut kept, mut pictures, mut size, mut trouble) = (Vec::<Vec<u8>>::new(), 0, String::new(), String::new());
    let mut decoder = crate::view::video_decoder().ok(); // the window's own, so this shows what the window would
    while began.elapsed() < Duration::from_secs(6) && !stop.load(Ordering::SeqCst) {
        let (key, frame) = match video.next_frame() {
            Ok(Some(frame)) => frame,
            Ok(None) => continue,
            Err(why) => {
                trouble = why;
                break;
            }
        };
        frames += 1;
        keys += key as usize;
        bytes += frame.len();
        if let Some(decoder) = decoder.as_mut() {
            match decoder.decode(&frame) {
                Ok(Some(picture)) => {
                    use openh264::formats::YUVSource;
                    let (w, h) = picture.dimensions();
                    pictures += 1;
                    size = format!(" of {w}x{h}");
                }
                Ok(None) => {}
                Err(e) => trouble = format!("decoder: {e}"),
            }
        }
        if kept.len() < 20 {
            kept.push(frame);
        }
    }
    let seconds = began.elapsed().as_secs_f64().max(0.1);
    let kind = match probe::kind(&kept) {
        probe::Kind::H264 { header: Some((profile, level)) } => format!("H.264 profile {profile} level {}.{} with its header", level / 10, level % 10),
        probe::Kind::H264 { header: None } => "H.264 with NO header".to_string(),
        probe::Kind::H265 => "H.265".to_string(),
        probe::Kind::Unknown => "unknown".to_string(),
    };
    let first = kept.first().map(|f| probe::first_bytes(f)).unwrap_or_else(|| "nothing".into());
    format!(
        "{frames} frames ({keys} key) in {seconds:.0}s, {:.1} Mbit/s, kind: {kind}, first bytes: {first}, built-in decoder: {pictures} pictures{size}{}",
        bytes as f64 * 8.0 / 1e6 / seconds,
        if trouble.is_empty() { String::new() } else { format!(", {trouble}") }
    )
}

/// The run of JPEGs for a couple of seconds.
fn jpeg_route(kvm: &Kvm) -> String {
    let mut pictures = match kvm.live_pictures() {
        Ok(pictures) => pictures,
        Err(why) => return why,
    };
    // Reading waits for as long as the KVM stays silent, so it gets its own thread and a deadline.
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(picture) = pictures.next_picture() {
            if tell.send(picture.len()).is_err() {
                return;
            }
        }
    });
    let (began, mut count, mut bytes) = (Instant::now(), 0, 0);
    while began.elapsed() < Duration::from_secs(3) {
        if let Ok(size) = told.recv_timeout(Duration::from_millis(200)) {
            count += 1;
            bytes += size;
        }
    }
    if count == 0 {
        "it answered, then sent no picture in 3s".to_string()
    } else {
        format!("{count} pictures in 3s, {:.1} Mbit/s", bytes as f64 * 8.0 / 1e6 / 3.0)
    }
}

/// Three stills, timed.
fn stills(kvm: &Kvm) -> String {
    let (began, mut count, mut bytes, mut trouble) = (Instant::now(), 0, 0, String::new());
    for _ in 0..3 {
        match kvm.snapshot() {
            Ok(jpeg) => {
                count += 1;
                bytes += jpeg.len();
            }
            Err(why) => trouble = format!(", {why}"),
        }
    }
    format!("{count} of 3 in {:.1}s, {} kB each{trouble}", began.elapsed().as_secs_f64(), bytes.checked_div(count).unwrap_or(0) / 1000)
}

/// Only letters, digits and the mildest punctuation: text that is safe to type into anything, a shell included.
fn safe_to_type(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_alphanumeric() || " .,:/=-".contains(c) { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn run(host: &str, type_it: bool, stop: &AtomicBool) -> Result<(), String> {
    let kvm = Kvm::open(host)?;
    if !kvm.knows_certificate() {
        return Err(kvm.not_known());
    }
    // A live channel that asks for the picture, as the window's does: the KVM runs its video only for one.
    let (channel, version) = kvm.channel(true)?;
    let keeper = Keeper::hold(channel);
    let mut lines = vec![format!(
        "kvmdeck {}{}, KVM server {version}",
        env!("CARGO_PKG_VERSION"),
        option_env!("KVMDECK_COMMIT").map(|c| format!(" {c}")).unwrap_or_default()
    )];
    eprintln!("looking at the KVM's picture: this takes about 20 seconds");

    lines.push(format!("own pipeline off: {}", answer(kvm.set_param("gl_webrtc=false"))));
    lines.push(format!("ask for H.264: {}", answer(kvm.set_param("video_format=0"))));
    let (began, mut state) = (Instant::now(), serde_json::Value::Null);
    let mut up = false;
    while began.elapsed() < Duration::from_secs(8) && !up {
        match kvm.streamer_state() {
            Ok(now) => {
                up = !now["result"]["streamer"].is_null();
                state = now;
            }
            Err(why) => {
                state = serde_json::Value::String(why);
                break;
            }
        }
        if !up {
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    lines.push(if up { format!("video program up after {:.1}s", began.elapsed().as_secs_f64()) } else { "video program NOT up after 8s".to_string() });
    if state.is_string() {
        lines.push(format!("its state: {}", state.as_str().unwrap_or_default()));
    } else {
        lines.push(format!("settings: {}", short(&state["result"]["params"], 260)));
        lines.push(format!("source: {}", short(&state["result"]["streamer"]["source"], 220)));
        lines.push(format!("h264: {}", short(&state["result"]["streamer"]["h264"], 220)));
    }
    lines.push(format!("H.264 route: {}", video_route(&kvm, stop)));
    lines.push(format!("JPEG route: {}", jpeg_route(&kvm)));
    lines.push(format!("stills: {}", stills(&kvm)));
    // The plain reason, when the KVM itself gives it: every way above is then up and has nothing to show.
    // Asked now, not taken from the start: a video program that is just starting may say it for a moment.
    if kvm.far_computer_silent() == Ok(true) {
        lines.push(format!("{}. If it is asleep, this may wake it: kvmdeck key {host} ShiftLeft", conn::NO_SIGNAL_WHY));
    }
    let held = keeper.hand_back();
    if held.is_none() {
        lines.push("note: the KVM closed the live channel while this report ran".to_string());
    }

    for line in &lines {
        println!("{line}");
    }
    if type_it {
        // One line, made of characters that do no harm wherever they land, then Enter.
        let text = safe_to_type(&format!("kvmdeck-report: {}", lines.join(". ")));
        eprintln!("typing the report on the far computer ({} characters)", text.chars().count());
        let mut steps = crate::keys::steps_for(&text)?;
        steps.extend([("Enter", true), ("Enter", false)]);
        // Type on the channel held all along, or on a fresh one if the KVM closed that.
        let mut channel = match held {
            Some(channel) => channel,
            None => kvm.channel(false)?.0,
        };
        conn::send_steps(&mut channel, &steps, Duration::from_millis(15), Duration::from_millis(10), stop)?;
        channel.close(None).ok();
        channel.flush().ok();
        eprintln!("typed");
    } else if let Some(mut channel) = held {
        channel.close(None).ok();
        channel.flush().ok();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_gets_typed_can_do_no_harm_in_a_shell() {
        let typed = safe_to_type("kvmdeck-report: a; rm -rf ~ | $(x) `y` > z & \"q\" {\"k\":1}\n next!");
        assert_eq!(typed, "kvmdeck-report: a rm -rf x y z q k :1 next");
        assert!(crate::keys::steps_for(&typed).is_ok(), "and every character of it can be typed");
    }

    #[test]
    fn long_values_are_cut_and_nothing_is_called_none() {
        assert_eq!(short(&serde_json::Value::Null, 10), "none");
        assert_eq!(short(&serde_json::json!({"a": 1}), 20), "{\"a\":1}");
        assert_eq!(short(&serde_json::json!("abcdefghijkl"), 5), "\"abcd...");
    }
}
