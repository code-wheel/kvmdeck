//! The window: the far screen's picture, with your keyboard and mouse going to the far computer while the
//! window has the keyboard. Three threads: this one draws and listens to you, one keeps the live channel
//! and sends what you do, one fetches pictures.

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use tungstenite::Message;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::PhysicalKey;
use winit::window::{Window, WindowId};

use crate::conn::{self, Channel, Kvm};
use crate::input::{self, Held};
use crate::strip;
use openh264::formats::YUVSource;

/// One picture of the far screen, ready to draw: three bytes a dot, red green blue.
struct Frame {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

/// What the other threads wake the window for.
enum Wake {
    /// A new picture, or news about why there is none, is in `Shared`.
    Picture,
    /// The live channel dropped, and why. kvmdeck is trying to get it back.
    Dropped(String),
    /// The live channel is back.
    Back,
    /// It cannot go on, and why.
    Lost(String),
    /// News of the shared clipboard: working, or why not. And which start of the helper it is news of.
    Clipboard(u32, Result<(), String>),
    /// Time to start the clipboard helper again, if that start of it is still the last one.
    ShareAgain(u32),
}

#[derive(Default)]
struct Shared {
    frame: Option<Frame>,
    trouble: Option<String>,
    /// How the picture comes: "live H.264", "live JPEG" or "stills".
    source: &'static str,
    /// Bytes of picture data taken in since the window last looked.
    bytes: u64,
    /// Pictures that came since the window last looked and were the same as the one before: nothing to draw,
    /// but they count as pictures.
    same: u32,
    /// Why each better way of getting the picture was given up, for the title to show.
    given_up: Vec<String>,
}

/// How one stretch of the live channel ended.
enum Ended {
    WindowClosed,
    Broke(String),
}

/// Sends what the window hands over, and listens so the server's own messages (and its "are you there"
/// checks) are answered. Returns when the window closes or the connection breaks.
fn carry(socket: &mut Channel, todo: &Receiver<String>) -> Ended {
    let (every, mut said) = (still_here_every(), Instant::now());
    loop {
        if said.elapsed() >= every {
            said = Instant::now();
            if let Err(e) = socket.send(conn::still_here()) {
                return Ended::Broke(format!("the connection to the KVM broke: {e}"));
            }
        }
        loop {
            match todo.try_recv() {
                Ok(text) => {
                    if let Err(e) = socket.send(Message::Text(text)) {
                        return Ended::Broke(format!("the connection to the KVM broke: {e}"));
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ended::WindowClosed,
            }
        }
        match socket.read() {
            Ok(Message::Close(_)) => return Ended::Broke("the KVM closed the connection".into()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Ended::Broke(format!("the connection to the KVM broke: {e}")),
        }
    }
}

/// How often an open window tells the KVM its sign-in is in use (see `conn::still_here`): far more often
/// than a Comet needs (once in the last 6 of its 12 hours), and still next to nothing.
/// (Tests set it shorter, to see it happen.)
fn still_here_every() -> Duration {
    let ms = std::env::var("KVMDECK_STILL_HERE_MS").ok().and_then(|ms| ms.parse().ok()).unwrap_or(10 * 60 * 1000);
    Duration::from_millis(ms)
}

/// Throw away what the window handed over while there was no connection: it must not arrive late.
/// False when the window has closed.
fn forget_waiting(todo: &Receiver<String>) -> bool {
    loop {
        match todo.try_recv() {
            Ok(_) => {}
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

/// Keeps the live channel for as long as the window is open. When the connection breaks it opens a new
/// one, again and again, until that works, the window closes, or the KVM says the sign-in has run out.
fn keep_channel(kvm: Arc<Kvm>, mut socket: Channel, todo: Receiver<String>, wake: EventLoopProxy<Wake>, done: Sender<()>) {
    let _done = done; // dropped when this thread ends, which is how the window knows
    loop {
        conn::quick_reads(&mut socket);
        match carry(&mut socket, &todo) {
            Ended::WindowClosed => {
                // The window let go of everything just before; give the server a moment to act on that
                // (it throws away what is still waiting when a session closes).
                std::thread::sleep(conn::LINGER);
                socket.close(None).ok();
                socket.flush().ok();
                return;
            }
            Ended::Broke(why) => {
                if wake.send_event(Wake::Dropped(why)).is_err() {
                    return;
                }
                socket = loop {
                    if !forget_waiting(&todo) {
                        return;
                    }
                    match kvm.channel(true) {
                        Ok((socket, _)) => break socket,
                        Err(why) if why.starts_with(conn::SIGNED_OUT) => {
                            wake.send_event(Wake::Lost(why)).ok();
                            return;
                        }
                        Err(_) => std::thread::sleep(Duration::from_secs(1)),
                    }
                };
                if !forget_waiting(&todo) || wake.send_event(Wake::Back).is_err() {
                    return;
                }
            }
        }
    }
}

fn decode(jpeg: &[u8]) -> Result<Frame, String> {
    let (width, height, rgb) = crate::picture::decode(jpeg)?;
    Ok(Frame { width, height, rgb })
}

/// Where the newest picture of the live run waits to be drawn. A newer one replaces it: drawing an old
/// picture late is worse than skipping it.
#[derive(Default)]
struct Newest {
    picture: Mutex<Option<Result<Vec<u8>, String>>>,
    news: Condvar,
    unwanted: AtomicBool,
}

/// How a try at the live picture ended.
enum Live {
    Stopped,
    SignedOut(String),
    /// The KVM says the far computer is sending it no picture. No way of getting the picture is at fault.
    NoSignal,
    /// `none_here`: the KVM plainly has no live picture to give, so there is no point asking again.
    Broke {
        showed_pictures: bool,
        none_here: bool,
        why: String,
    },
}

/// Hands a picture (or the reason there is none) to the window, with how it came and how many bytes it took.
/// `Ok(None)` is a picture the same as the last one handed over. False when the window is gone.
type Publish<'a> = dyn Fn(Result<Option<Frame>, String>, &'static str, usize) -> bool + 'a;

/// The last picture of the video that was handed to the window, as the decoder gave it: brightness and the
/// two colours, each its rows with no padding.
#[derive(Default)]
struct LastPicture {
    size: (usize, usize),
    planes: [Vec<u8>; 3],
}

/// The rows of one plane of a decoded picture, without the padding at the end of each.
fn rows((plane, stride, (width, height)): (&[u8], usize, (usize, usize))) -> impl Iterator<Item = &[u8]> {
    (0..height).map(move |y| &plane[y * stride..][..width])
}

impl LastPicture {
    /// Whether this picture differs from the last one, which it then takes the place of. A KVM goes on
    /// sending pictures of a screen that is not changing (a Comet 60 a second), and turning each into red,
    /// green and blue and drawing it costs many times what this look does.
    fn changes_to(&mut self, picture: &impl YUVSource) -> bool {
        let (size, strides) = (picture.dimensions(), picture.strides());
        let half = (size.0 / 2, size.1 / 2);
        let new = [(picture.y(), strides.0, size), (picture.u(), strides.1, half), (picture.v(), strides.2, half)];
        let same = self.size == size && new.iter().zip(&self.planes).all(|(&new, last)| rows(new).eq(last.chunks_exact(new.2 .0.max(1))));
        if !same {
            self.size = size;
            for (&new, last) in new.iter().zip(&mut self.planes) {
                last.clear();
                rows(new).for_each(|row| last.extend_from_slice(row));
            }
        }
        !same
    }
}

/// One way of getting the picture: runs for as long as that way works.
type Show = fn(&Kvm, &Publish, &AtomicBool) -> Live;

/// How long a way of getting the picture may take to show its first one before the next way gets its turn.
/// (Long enough for a KVM to restart its video program after being switched to the standard one.)
const FIRST_PICTURE: Duration = Duration::from_secs(10);

/// Shows the KVM's H.264 video for as long as it comes.
/// The H.264 decoder, set up for a KVM's live video.
///
/// Left to itself the decoder's wrapper takes out ("flushes") whatever picture the decoder is holding after
/// every frame. Baseline video is never held, so for that it does nothing. Any other kind is held one
/// picture back, in case a later one belongs before it, and each flush leaves one of the decoder's few
/// picture slots marked busy for good. A real Comet sends High profile and numbers its pictures in twos,
/// which this decoder never lets go by itself: so every frame was flushed, the slots ran out on the fifth
/// frame after each key frame ("out of memory"), and nothing more could be read until the next key frame.
/// In the window that was two pictures a second with an error flickering in the title.
///
/// With no flush each picture comes out when the next frame goes in: one frame later (a sixtieth of a
/// second on a Comet, which sends frames even when the screen is still), and nothing is used up.
pub fn video_decoder() -> Result<openh264::decoder::Decoder, openh264::Error> {
    use openh264::decoder::{Decoder, DecoderConfig, Flush};
    Decoder::with_api_config(openh264::OpenH264API::from_source(), DecoderConfig::new().flush_after_decode(Flush::NoFlush))
}

fn show_video(kvm: &Kvm, publish: &Publish, stop: &AtomicBool) -> Live {
    let mut video = match kvm.video() {
        Ok(video) => video,
        Err(why) if why.starts_with(conn::SIGNED_OUT) => return Live::SignedOut(why),
        Err(why) => return Live::Broke { showed_pictures: false, none_here: why.starts_with("the KVM"), why },
    };
    let mut decoder = match video_decoder() {
        Ok(decoder) => decoder,
        Err(e) => return Live::Broke { showed_pictures: false, none_here: true, why: format!("the KVM's video cannot be read here: {e}") },
    };
    let (mut showed_pictures, mut bad_in_a_row, mut bytes) = (false, 0, 0);
    // What came before the first picture, in case none ever does: that is what tells us why.
    let (mut opened, mut frames, mut first, mut trouble) = (Instant::now(), 0, Vec::<Vec<u8>>::new(), String::new());
    let mut tried_afresh = false;
    // Starts empty each time the video is opened, so the first picture of a new connection is always drawn.
    let mut last = LastPicture::default();
    while !stop.load(Ordering::SeqCst) {
        if !showed_pictures && !tried_afresh && frames > 0 && opened.elapsed() > Duration::from_secs(4) {
            // Frames come but no picture. Two causes can be put right from here, and both end in starting the
            // KVM's video afresh, because a stream started afresh begins with the header a decoder needs:
            // the KVM is still sending H.265 (ask for H.264 once more first), or we joined an H.264 stream
            // that does not repeat its header.
            tried_afresh = true;
            let cause = crate::probe::kind(&first);
            if cause == crate::probe::Kind::H265 {
                kvm.set_param("video_format=0").ok();
            }
            if cause == crate::probe::Kind::H265 || cause == (crate::probe::Kind::H264 { header: None }) {
                eprintln!("kvmdeck: the video gave no picture ({}): starting the KVM's video afresh", crate::probe::why_no_picture(&first));
                kvm.restart_video().ok();
                first.clear();
                opened = Instant::now(); // a fresh start gets a fresh wait
            }
        }
        if !showed_pictures && opened.elapsed() > FIRST_PICTURE {
            // A route that connects and then shows nothing must not keep the window waiting: say what was
            // seen, and let the next way have its turn.
            // The plain reason goes last, where a title bar cut short still shows it in the terminal line.
            let seen = if frames == 0 { String::new() } else { format!(" (they start {}{trouble})", crate::probe::first_bytes(&first[0])) };
            let why = format!(
                "the KVM's H.264 route sent {frames} frames in {} seconds and none became a picture{seen}: {}",
                FIRST_PICTURE.as_secs(),
                crate::probe::why_no_picture(&first)
            );
            return Live::Broke { showed_pictures: false, none_here: true, why };
        }
        let frame = match video.next_frame() {
            Ok(Some((_, frame))) => frame,
            Ok(None) => {
                // A quiet second. A screen that is not changing sends nothing, and neither does a far computer
                // whose screen has gone to sleep or been switched off. The KVM knows which it is. (Asked only
                // while it answers on this route: one that has gone dead must not be kept waiting on that.)
                if video.is_answering() && kvm.far_computer_silent() == Ok(true) {
                    return Live::NoSignal;
                }
                continue;
            }
            Err(why) => return Live::Broke { showed_pictures, none_here: false, why },
        };
        bytes += frame.len();
        frames += 1;
        if first.len() < 20 && !showed_pictures {
            first.push(frame.clone()); // kept only until the first picture, to explain it if none comes
        }
        let picture = match decoder.decode(&frame) {
            Ok(Some(picture)) => picture,
            Ok(None) => continue, // not a whole picture yet
            Err(e) => {
                // A frame that cannot be read spoils the ones that build on it: start again from a key frame.
                trouble = format!("; the decoder says: {e}");
                bad_in_a_row += 1;
                if showed_pictures && bad_in_a_row > 30 {
                    return Live::Broke { showed_pictures, none_here: false, why: format!("the KVM's video cannot be read: {e}") };
                }
                video.ask_for_key_frame();
                continue;
            }
        };
        bad_in_a_row = 0;
        let frame = last.changes_to(&picture).then(|| {
            let (width, height) = picture.dimensions();
            let mut rgb = vec![0; width * height * 3];
            picture.write_rgb8(&mut rgb);
            Frame { width: width as u32, height: height as u32, rgb }
        });
        showed_pictures = true;
        if !publish(Ok(frame), "live H.264", std::mem::take(&mut bytes)) {
            break;
        }
    }
    Live::Stopped
}

/// Shows the KVM's live picture for as long as it comes.
fn show_live(kvm: &Kvm, publish: &Publish, stop: &AtomicBool) -> Live {
    let mut pictures = match kvm.live_pictures() {
        Ok(pictures) => pictures,
        Err(why) if why.starts_with(conn::SIGNED_OUT) => return Live::SignedOut(why),
        Err(why) => return Live::Broke { showed_pictures: false, none_here: why.starts_with("the KVM"), why },
    };
    let newest = Arc::new(Newest::default());
    let for_reader = newest.clone();
    // One thread only reads, so pictures never pile up unread on the line; this one draws the newest.
    std::thread::spawn(move || loop {
        let next = pictures.next_picture();
        let ended = next.is_err();
        *for_reader.picture.lock().unwrap() = Some(next);
        for_reader.news.notify_one();
        if ended || for_reader.unwanted.load(Ordering::SeqCst) {
            return;
        }
    });
    let (mut showed_pictures, opened) = (false, Instant::now());
    loop {
        let next = {
            let mut picture = newest.picture.lock().unwrap();
            loop {
                if let Some(next) = picture.take() {
                    break Some(next);
                }
                if stop.load(Ordering::SeqCst) {
                    break None;
                }
                if !showed_pictures && opened.elapsed() > FIRST_PICTURE {
                    // It connected and then sent nothing: do not keep the window waiting on it.
                    break Some(Err(format!("the KVM's run of JPEGs sent nothing in {} seconds", FIRST_PICTURE.as_secs())));
                }
                picture = newest.news.wait_timeout(picture, Duration::from_millis(200)).unwrap().0;
            }
        };
        let mut bytes = 0;
        let frame = match next {
            None => {
                newest.unwanted.store(true, Ordering::SeqCst);
                return Live::Stopped;
            }
            Some(jpeg) => jpeg.and_then(|jpeg| {
                bytes = jpeg.len();
                decode(&jpeg)
            }),
        };
        match frame {
            Ok(frame) => {
                showed_pictures = true;
                if !publish(Ok(Some(frame)), "live JPEG", bytes) {
                    newest.unwanted.store(true, Ordering::SeqCst);
                    return Live::Stopped;
                }
            }
            Err(why) => {
                newest.unwanted.store(true, Ordering::SeqCst);
                // A run that never showed a picture is not worth asking for again.
                return Live::Broke { showed_pictures, none_here: !showed_pictures && why.starts_with("the KVM's run of JPEGs sent nothing"), why };
            }
        }
    }
}

/// What came of asking the KVM whether the far computer is sending it a picture.
enum Signal {
    /// The KVM does not say there is none: whatever is wrong is something else.
    There,
    /// There was none, the window said so, and now there is one again.
    Back,
    /// The window closed, or the sign-in ran out, while waiting for one.
    Over,
}

/// If the KVM says the far computer is sending it no picture (its screen is asleep, off, or unplugged), says
/// so in the window and the terminal and waits here until a picture comes again. Nothing is sent to the far
/// computer to find this out or to wake it: that is left to the person at the window.
///
/// `source`: the way of getting the picture that was in use, for the window to go on naming.
fn wait_for_signal(kvm: &Kvm, publish: &Publish, source: &'static str, wake: &EventLoopProxy<Wake>, stop: &AtomicBool) -> Signal {
    let (mut looks_without, mut said) = (0, false);
    while !stop.load(Ordering::SeqCst) {
        match kvm.far_computer_silent() {
            Ok(true) => {
                looks_without += 1;
                // Said at the second look: a video program that is only just starting may report no picture
                // for a moment.
                if looks_without == 2 {
                    said = true;
                    let why = format!("{}. A key pressed here may wake it (Shift is a safe one)", conn::NO_SIGNAL_WHY);
                    eprintln!("kvmdeck: {why}");
                    if !publish(Err(why), source, 0) {
                        return Signal::Over;
                    }
                }
            }
            Ok(false) if said => {
                eprintln!("kvmdeck: the far computer sends a picture again");
                return Signal::Back;
            }
            Ok(false) => return Signal::There,
            Err(why) if why.starts_with(conn::SIGNED_OUT) => {
                wake.send_event(Wake::Lost(why)).ok();
                return Signal::Over;
            }
            // The KVM cannot be asked just now. Once the window has said "no picture" it goes on waiting (a
            // connection that dropped is the live channel's to report and to get back); before that, it is
            // not for this to explain.
            Err(_) if said => {}
            Err(_) => return Signal::There,
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Signal::Over
}

/// Keeps the window's picture fresh. First choice is the KVM's live picture. A KVM that has none, or whose
/// live picture never starts, is asked for one still after another instead.
///
/// `skip_ways`: how many of the better ways to leave untried (the user asked for a plainer one).
fn fetch_pictures(kvm: Arc<Kvm>, shared: Arc<Mutex<Shared>>, wake: EventLoopProxy<Wake>, stop: Arc<AtomicBool>, skip_ways: usize) {
    // Hand a picture (or the reason there is none) to the window, with how it came and how many bytes it
    // took to get. False when the window is gone.
    let publish = |result: Result<Option<Frame>, String>, source: &'static str, bytes: usize| -> bool {
        {
            let mut shared = shared.lock().unwrap();
            shared.source = source;
            shared.bytes += bytes as u64;
            match result {
                Ok(frame) => {
                    match frame {
                        Some(frame) => shared.frame = Some(frame),
                        None => shared.same += 1, // one still waiting to be drawn goes on waiting
                    }
                    shared.trouble = None;
                }
                Err(why) => shared.trouble = Some(why),
            }
        }
        wake.send_event(Wake::Picture).is_ok()
    };
    // Best first: H.264 video is a small fraction of the bytes of the others. Then the run of JPEGs.
    // A way that the KVM does not have, or that never shows a picture in three tries, is given up on.
    let ways: [(&'static str, Show); 2] = [("live H.264", show_video), ("live JPEG", show_live)];
    if skip_ways >= ways.len() {
        // Held to stills: a Comet showing its own video for its web page has none to give (its video program
        // is off), so switch it to the standard video, as the other ways do.
        kvm.use_the_standard_video().ok();
    }
    for (name, show) in ways.into_iter().skip(skip_ways) {
        let mut tries_with_no_picture = 0;
        while tries_with_no_picture < 3 {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let ended = show(&kvm, &publish, &stop);
            if matches!(ended, Live::NoSignal | Live::Broke { .. }) {
                // A far computer that sends the KVM nothing is no fault of this way of getting the picture.
                // Say so, wait for its picture, and then try this same way again with nothing held against it.
                match wait_for_signal(&kvm, &publish, name, &wake, &stop) {
                    Signal::Over => return,
                    Signal::Back => continue,
                    Signal::There => {}
                }
            }
            match ended {
                Live::Stopped => return,
                Live::SignedOut(why) => {
                    wake.send_event(Wake::Lost(why)).ok();
                    return;
                }
                Live::NoSignal => {} // it was only for a moment: carry on
                Live::Broke { showed_pictures, none_here, why } => {
                    tries_with_no_picture = if showed_pictures {
                        0
                    } else if none_here {
                        3
                    } else {
                        tries_with_no_picture + 1
                    };
                    if tries_with_no_picture < 3 {
                        if !publish(Err(why), name, 0) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    } else {
                        // Say why, where it can be read: in the terminal now, and in the title from here on.
                        let note = format!("no {}: {why}", name.trim_start_matches("live "));
                        eprintln!("kvmdeck: {note}");
                        shared.lock().unwrap().given_up.push(note);
                    }
                }
            }
        }
    }
    while !stop.load(Ordering::SeqCst) {
        let began = Instant::now();
        let jpeg = kvm.snapshot();
        let bytes = jpeg.as_ref().map_or(0, Vec::len);
        let still = jpeg.and_then(|jpeg| decode(&jpeg));
        let failed = still.is_err();
        if let Err(why) = &still {
            if why.starts_with(conn::SIGNED_OUT) {
                wake.send_event(Wake::Lost(why.clone())).ok();
                return;
            }
            // No still to show. If that is because the far computer sends the KVM nothing, say that.
            match wait_for_signal(&kvm, &publish, "stills", &wake, &stop) {
                Signal::Over => return,
                Signal::Back => continue,
                Signal::There => {}
            }
        }
        if !publish(still.map(Some), "stills", bytes) {
            return; // the window is gone
        }
        std::thread::sleep(if failed { Duration::from_millis(500) } else { Duration::from_millis(15).saturating_sub(began.elapsed()) });
    }
}

struct App {
    host: String,
    todo: Option<Sender<String>>,
    shared: Arc<Mutex<Shared>>,
    window: Option<Arc<Window>>,
    surface: Option<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    frame: Option<Frame>,
    rect: input::Rect,
    held: Held,
    cursor: Option<(f64, f64)>,
    wanted_move: Option<(i32, i32)>,
    focused: bool,
    pictures: u32,
    since: Instant,
    rate: u32,
    trouble: Option<String>,
    source: &'static str,
    /// Bytes of picture data in the second now being counted, and megabits a second over the last one.
    bytes: u64,
    megabits: f64,
    given_up: Vec<String>,
    /// The live channel is down, and why. Nothing typed reaches the far computer until it is back.
    dropped: Option<String>,
    /// Why it ended, when that was not the user's choice.
    ended: Option<String>,
    sharing: Sharing,
    /// The mouse is on the strip's box.
    on_the_box: bool,
    /// Say everything in the title bar, not only what is out of the ordinary.
    full_title: bool,
    /// The window has had its one chance to grow to the far screen's own size, at the first picture.
    sized_to_picture: bool,
}

/// The shared clipboard, as the window keeps it: the box in the strip, and the helper while it runs.
struct Sharing {
    kvm: Arc<Kvm>,
    wake: EventLoopProxy<Wake>,
    /// The box is ticked.
    on: bool,
    /// It was ticked, and which computer the far one is has never been said.
    not_set_up: bool,
    /// Counts the starts of the helper, so that news of an earlier one is not taken for news of this one.
    turn: u32,
    helper: Option<crate::share::Sharing>,
    /// Working, or why not. None until the helper has answered.
    news: Option<Result<(), String>>,
    /// How many starts in a row have failed.
    failed: u32,
}

impl Sharing {
    fn new(kvm: Arc<Kvm>, wake: EventLoopProxy<Wake>) -> Sharing {
        Sharing { kvm, wake, on: false, not_set_up: false, turn: 0, helper: None, news: None, failed: 0 }
    }

    /// Tick the box, or untick it. Which computer the far one is comes from the command line, once.
    fn switch(&mut self, on: bool) {
        self.turn += 1;
        (self.helper, self.news, self.failed) = (None, None, 0);
        self.not_set_up = on && self.kvm.clipboard().is_none();
        self.on = on && !self.not_set_up;
        if self.on {
            self.start();
        }
    }

    fn start(&mut self) {
        let Some(command) = self.kvm.clipboard() else { return };
        self.turn += 1;
        let (turn, wake) = (self.turn, self.wake.clone());
        let tell = move |news| {
            wake.send_event(Wake::Clipboard(turn, news)).ok();
        };
        // It is an extra: if it cannot start, the window works all the same and says why.
        match crate::share::start(&command, tell.clone()) {
            Ok(helper) => self.helper = Some(helper),
            Err(why) => tell(Err(why)),
        }
    }

    /// Whether this was news of the helper that counts now.
    fn heard(&mut self, turn: u32, news: Result<(), String>) -> bool {
        if turn != self.turn || !self.on {
            return false;
        }
        match &news {
            Ok(()) => {
                eprintln!("kvmdeck: clipboard shared with the far computer");
                self.failed = 0;
            }
            Err(why) => {
                if self.news.as_ref() != Some(&news) {
                    eprintln!("kvmdeck: clipboard not shared: {why}");
                }
                // The far computer may only be asleep or starting up, so the box stays ticked and it is tried again.
                self.helper = None;
                let (wait, wake) = (try_again_after(self.failed), self.wake.clone());
                self.failed += 1;
                std::thread::spawn(move || {
                    std::thread::sleep(wait);
                    wake.send_event(Wake::ShareAgain(turn)).ok();
                });
            }
        }
        self.news = Some(news);
        true
    }

    fn again(&mut self, turn: u32) {
        if turn == self.turn && self.on {
            self.start();
        }
    }

    fn state(&self) -> strip::State<'_> {
        match &self.news {
            _ if self.not_set_up => strip::State::NotSetUp,
            _ if !self.on => strip::State::Off,
            None => strip::State::Starting,
            Some(Ok(())) => strip::State::On,
            Some(Err(why)) => strip::State::Failed(why),
        }
    }
}

/// How long to leave it before the clipboard helper is started again: 5 seconds, then twice as long each time it
/// fails, up to 5 minutes.
fn try_again_after(failed: u32) -> Duration {
    Duration::from_secs((5 << failed.min(6)).min(300))
}

const BAR: u32 = 0x0020_2020;

/// The size the window grows to when the far screen's first picture comes, or None to stay as it is.
///
/// The picture's own size, so that each of its dots is one of the window's and nothing is averaged away: when
/// that is larger than the window, and fits on the screen with room left for the desktop's bars, the window's
/// frame and the strip under the picture (a twentieth of the screen across, a tenth down). The window never shrinks by itself: a far
/// screen smaller than the window is shown larger.
fn size_to_grow_to(window: (u32, u32), picture: (u32, u32), screen: Option<(u32, u32)>) -> Option<(u32, u32)> {
    let (across, down) = screen?;
    let larger = picture.0 > window.0 || picture.1 > window.1;
    let fits = picture.0 as u64 * 20 <= across as u64 * 19 && picture.1 as u64 * 10 <= down as u64 * 9;
    (larger && fits).then_some(picture)
}

/// The best way of getting the picture, as the title names it. Nothing needs saying about it when it is in use.
const BEST: &str = "live H.264";

/// What the title bar says.
///
/// Said in full it is everything: the picture's size, how many a second, how it comes, how much data it
/// takes, why a better way is not in use, where the keyboard goes, and the clipboard. That is more than a
/// title bar holds. So unless it is asked for (`--full-title`), whatever is as it should be is left out:
/// when all is well the title is the KVM's name and the pictures a second, and it grows a part for each
/// thing that is not as it should be.
struct Title<'a> {
    host: &'a str,
    full: bool,
    /// The picture's width and height, once there is one.
    size: Option<(u32, u32)>,
    rate: u32,
    source: &'a str,
    megabits: f64,
    given_up: &'a [String],
    trouble: Option<&'a str>,
    dropped: bool,
    focused: bool,
    clipboard: Option<&'a Result<(), String>>,
}

impl Title<'_> {
    fn text(&self) -> String {
        let picture = match (self.size, self.trouble) {
            (_, Some(why)) if why.starts_with(conn::NO_SIGNAL) => why.to_string(),
            (_, Some(why)) => format!("no picture: {why}"),
            (Some((width, height)), None) => {
                let why_not_better = if self.given_up.is_empty() { String::new() } else { format!(" ({})", self.given_up.join("; ")) };
                if self.full {
                    format!("{width}x{height}, {} pictures a second, {}, {:.1} Mbit/s{why_not_better}", self.rate, self.source, self.megabits)
                } else if self.source == BEST && self.given_up.is_empty() {
                    format!("{} pictures a second", self.rate)
                } else {
                    // A plainer way is in use, asked for or fallen back to: that explains a slow picture, so say it.
                    format!("{} pictures a second, {}{why_not_better}", self.rate, self.source)
                }
            }
            (None, None) => "waiting for the first picture".to_string(),
        };
        let mut parts = vec![format!("kvmdeck: {}", self.host), picture];
        match (self.dropped, self.focused) {
            (true, _) => parts.push("connection lost, trying again".to_string()),
            (false, false) => parts.push("click here to use the far computer".to_string()),
            (false, true) if self.full => parts.push("keyboard and mouse go to the far computer".to_string()),
            (false, true) => {}
        }
        match self.clipboard {
            Some(Err(why)) => parts.push(format!("clipboard not shared: {why}")),
            Some(Ok(())) if self.full => parts.push("clipboard shared".to_string()),
            Some(Ok(())) | None => {}
        }
        parts.join("  |  ")
    }
}

impl App {
    fn send(&self, text: String) {
        if let Some(todo) = &self.todo {
            todo.send(text).ok();
        }
    }

    /// Nobody here is holding anything any more: tell the far computer so.
    fn let_go(&mut self) {
        for message in self.held.let_go() {
            self.send(message);
        }
    }

    fn finish(&mut self, event_loop: &ActiveEventLoop) {
        self.let_go();
        event_loop.exit();
    }

    /// The mouse only needs to be where it is now, not everywhere it has been since the last send.
    fn send_move(&mut self) {
        if let Some(to) = self.wanted_move.take() {
            self.send(input::move_message(to));
        }
    }

    fn over_picture(&self) -> Option<(i32, i32)> {
        input::far_position(self.cursor?, self.rect)
    }

    fn retitle(&self) {
        let Some(window) = &self.window else { return };
        let title = Title {
            host: &self.host,
            full: self.full_title,
            size: self.frame.as_ref().map(|frame| (frame.width, frame.height)),
            rate: self.rate,
            source: self.source,
            megabits: self.megabits,
            given_up: &self.given_up,
            trouble: self.trouble.as_deref(),
            dropped: self.dropped.is_some(),
            focused: self.focused,
            clipboard: self.sharing.news.as_ref(),
        };
        window.set_title(&title.text());
    }

    /// The first picture has come: grow the window to the far screen's own size, if it should (see
    /// `size_to_grow_to`). Once only: after that, the window's size is the user's to choose.
    fn grow_to_picture(&mut self, picture: (u32, u32)) {
        let Some(window) = self.window.clone() else { return };
        self.sized_to_picture = true;
        let size = window.inner_size();
        let screen = window.current_monitor().map(|monitor| (monitor.size().width, monitor.size().height));
        if let Some(picture) = size_to_grow_to((size.width, size.height.saturating_sub(self.strip())), picture, screen) {
            self.resize_window(&window, picture);
        }
    }

    /// Ctrl+Alt+0: the window becomes the far screen's own size, whatever size it is now.
    fn snap_to_own_size(&mut self) {
        let (Some(window), Some(frame)) = (self.window.clone(), self.frame.as_ref()) else { return };
        let picture = (frame.width, frame.height);
        if window.is_maximized() {
            window.set_maximized(false);
        }
        self.resize_window(&window, picture);
    }

    /// How tall the strip under the picture is on this desktop.
    fn strip(&self) -> u32 {
        self.window.as_ref().map_or(0, |window| strip::height(window.scale_factor()))
    }

    /// Makes the window the size at which the picture is this large, with the strip under it.
    fn resize_window(&mut self, window: &Window, (width, height): (u32, u32)) {
        // Where the size is taken at once, no word of the change may follow: place the picture for it now.
        if window.request_inner_size(PhysicalSize::new(width, height + self.strip())).is_some() {
            self.place_picture();
            window.request_redraw();
        }
    }

    fn place_picture(&mut self) {
        let Some(window) = &self.window else { return };
        let size = window.inner_size();
        self.rect = match &self.frame {
            Some(frame) => input::picture_rect((size.width, size.height.saturating_sub(self.strip())), (frame.width, frame.height)),
            None => (0, 0, 0, 0),
        };
    }

    fn draw(&mut self) {
        self.place_picture();
        let (rx, ry, rw, rh) = self.rect;
        let (Some(window), Some(surface)) = (&self.window, &mut self.surface) else { return };
        let size = window.inner_size();
        let (Some(width), Some(height)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return };
        if surface.resize(width, height).is_err() {
            return;
        }
        let Ok(mut buffer) = surface.buffer_mut() else { return };
        let across = size.width as usize;
        match &self.frame {
            Some(frame) if rw > 0 && rh > 0 && buffer.len() == across * size.height as usize => {
                buffer.fill(BAR);
                crate::resize::fit(&frame.rgb, frame.width, frame.height, (rw, rh), &mut buffer, across, (rx, ry));
            }
            _ => buffer.fill(BAR),
        }
        strip::draw(&mut buffer, (size.width, size.height), window.scale_factor(), self.sharing.state(), self.on_the_box);
        buffer.present().ok();
    }

    fn redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    /// Keeps the box lit while the mouse is on it.
    fn look_at_the_box(&mut self) {
        let Some(window) = &self.window else { return };
        let size = window.inner_size();
        let now = self.cursor.is_some_and(|at| strip::on_the_box(at, (size.width, size.height), window.scale_factor()));
        if now != self.on_the_box {
            self.on_the_box = now;
            self.redraw();
        }
    }

    /// The box was clicked: share the clipboard from now on, or stop, and remember which.
    fn click_the_box(&mut self) {
        self.sharing.switch(!self.sharing.on);
        if !self.sharing.not_set_up {
            if let Err(why) = self.sharing.kvm.share_clipboard(self.sharing.on) {
                eprintln!("kvmdeck: this is not remembered for the next window: {why}");
            }
        }
        self.retitle();
        self.redraw();
    }
}

impl ApplicationHandler<Wake> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        // The window carries its own icon, for the desktops that look at it, and the name a desktop entry is
        // matched by, for those that do not (see desktop.rs).
        let icon = winit::window::Icon::from_rgba(crate::desktop::ICON_RGBA.to_vec(), crate::desktop::ICON_SIZE, crate::desktop::ICON_SIZE).ok();
        let attributes = Window::default_attributes()
            .with_title(format!("kvmdeck: {}", self.host))
            .with_inner_size(LogicalSize::new(1280.0, 720.0 + strip::TALL))
            .with_window_icon(icon);
        #[cfg(target_os = "linux")]
        let attributes = {
            use winit::platform::{wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11};
            let attributes = WindowAttributesExtX11::with_name(attributes, crate::desktop::NAME, crate::desktop::NAME);
            WindowAttributesExtWayland::with_name(attributes, crate::desktop::NAME, crate::desktop::NAME)
        };
        let made = event_loop.create_window(attributes).map_err(|e| e.to_string()).and_then(|window| {
            let window = Arc::new(window);
            let context = softbuffer::Context::new(window.clone()).map_err(|e| e.to_string())?;
            let surface = softbuffer::Surface::new(&context, window.clone()).map_err(|e| e.to_string())?;
            Ok((window, surface))
        });
        match made {
            Ok((window, surface)) => {
                self.window = Some(window);
                self.surface = Some(surface);
                self.retitle();
            }
            Err(why) => {
                self.ended = Some(format!("cannot open a window here: {why}"));
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, wake: Wake) {
        match wake {
            Wake::Lost(why) => {
                self.ended = Some(why);
                self.finish(event_loop);
            }
            Wake::Dropped(why) => {
                // The far computer's side of the session is gone, and with it whatever it was holding for us
                // (the server lets go of everything when a session ends). So we hold nothing either.
                self.held = Held::default();
                self.dropped = Some(why);
                self.retitle();
            }
            Wake::Back => {
                self.dropped = None;
                self.retitle();
            }
            Wake::Clipboard(turn, news) => {
                if self.sharing.heard(turn, news) {
                    self.retitle();
                    self.redraw();
                }
            }
            Wake::ShareAgain(turn) => self.sharing.again(turn),
            Wake::Picture => {
                if crate::STOP.load(Ordering::SeqCst) {
                    return self.finish(event_loop);
                }
                let (frame, trouble, source) = {
                    let mut shared = self.shared.lock().unwrap();
                    self.bytes += std::mem::take(&mut shared.bytes);
                    self.pictures += std::mem::take(&mut shared.same);
                    if shared.given_up.len() != self.given_up.len() {
                        self.given_up = shared.given_up.clone();
                    }
                    (shared.frame.take(), shared.trouble.clone(), shared.source)
                };
                let changed = trouble != self.trouble || source != self.source || (frame.is_some() && self.frame.is_none());
                if source != self.source && !source.is_empty() {
                    eprintln!("kvmdeck: picture: {source}");
                }
                self.source = source;
                self.trouble = trouble;
                let mut redraw = frame.is_some();
                if let Some(frame) = frame {
                    if !self.sized_to_picture {
                        self.grow_to_picture((frame.width, frame.height));
                    }
                    self.frame = Some(frame);
                    self.pictures += 1;
                }
                if self.trouble.as_deref().is_some_and(|why| why.starts_with(conn::NO_SIGNAL)) {
                    // What is drawn is no longer the far screen. Better a dark window that says why than a
                    // picture that looks alive and is not. (That goes for one that came just before the news.)
                    redraw |= self.frame.take().is_some();
                }
                if self.since.elapsed() >= Duration::from_secs(1) {
                    let seconds = self.since.elapsed().as_secs_f64();
                    self.megabits = std::mem::take(&mut self.bytes) as f64 * 8.0 / 1e6 / seconds;
                    self.rate = (self.pictures as f64 / seconds).round() as u32;
                    self.pictures = 0;
                    self.since = Instant::now();
                    self.retitle();
                } else if changed {
                    self.retitle();
                }
                if redraw {
                    self.place_picture();
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => self.finish(event_loop),
            WindowEvent::Focused(now) => {
                self.focused = now;
                if !now {
                    // The keyboard has gone to another window: any release from here on would never reach us.
                    self.let_go();
                }
                self.retitle();
            }
            WindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else { return };
                let Some(name) = input::key_name(code) else { return };
                let message = match event.state {
                    // The one key the window keeps for itself (Ctrl+Alt+0): the far screen's own size.
                    ElementState::Pressed if self.focused && !is_synthetic && self.held.is_own_size_key(name) => {
                        self.snap_to_own_size();
                        None
                    }
                    // Only a key pressed while this window has the keyboard is the far computer's business.
                    // A key already down when the window gets the keyboard (say the Alt of Alt+Tab) arrives
                    // here as a made-up press: passing it on would tap that key on the far computer.
                    ElementState::Pressed if self.focused && !is_synthetic => self.held.key_down(name),
                    ElementState::Pressed => None,
                    ElementState::Released => self.held.key_up(name),
                };
                if let Some(message) = message {
                    self.send(message);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = Some((position.x, position.y));
                self.look_at_the_box();
                if let Some(to) = self.over_picture() {
                    self.wanted_move = Some(to);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor = None;
                self.look_at_the_box();
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } if self.on_the_box => self.click_the_box(),
            WindowEvent::MouseInput { state, button, .. } => {
                let name = match button {
                    MouseButton::Left => "left",
                    MouseButton::Right => "right",
                    MouseButton::Middle => "middle",
                    _ => return,
                };
                let message = match state {
                    // A press counts only on the picture; a release always, so no button is left down.
                    ElementState::Pressed if self.over_picture().is_some() => {
                        self.send_move();
                        self.held.button_down(name)
                    }
                    ElementState::Pressed => None,
                    ElementState::Released => {
                        self.send_move();
                        self.held.button_up(name)
                    }
                };
                if let Some(message) = message {
                    self.send(message);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.over_picture().is_none() {
                    return;
                }
                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x as f64, y as f64),
                    MouseScrollDelta::PixelDelta(by) => (by.x, by.y),
                };
                let notch = |v: f64| {
                    if v > 0.0 {
                        5
                    } else if v < 0.0 {
                        -5
                    } else {
                        0
                    }
                };
                self.send(input::wheel_message((notch(x), notch(y))));
            }
            WindowEvent::Resized(_) => {
                self.place_picture();
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => self.draw(),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        self.send_move();
    }
}

/// Open the window on a KVM and stay until it is closed.
///
/// `skip_ways`: how many of the better ways of getting the picture to leave untried (0: none).
/// `full_title`: say everything in the title bar, not only what is out of the ordinary.
pub fn run(kvm: Kvm, skip_ways: usize, full_title: bool) -> Result<(), String> {
    if !kvm.knows_certificate() {
        return Err(kvm.not_known());
    }
    // Before anything else, so that a desktop has had a moment to notice a new entry by the time the window opens.
    // The icon is an extra: without it the window works all the same.
    match crate::desktop::settle() {
        Ok(Some((entry, icon))) => eprintln!("kvmdeck: put its icon where a desktop looks for one: {} and {}", entry.display(), icon.display()),
        Ok(None) => {}
        Err(why) => eprintln!("kvmdeck: its icon is not in place for the desktop ({why}); the window works without it"),
    }
    let (host, kvm) = (kvm.host.clone(), Arc::new(kvm));
    let (socket, _) = kvm.channel(true)?;
    let event_loop = EventLoop::<Wake>::with_user_event().build().map_err(|e| format!("cannot open a window here: {e}"))?;
    let (todo, waiting) = mpsc::channel();
    let shared = Arc::new(Mutex::new(Shared::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let (wake, for_channel) = (event_loop.create_proxy(), kvm.clone());
    let (done, channel_done) = mpsc::channel();
    std::thread::spawn(move || keep_channel(for_channel, socket, waiting, wake, done));
    let (wake, for_pictures, stop_pictures) = (event_loop.create_proxy(), shared.clone(), stop.clone());
    let kvm_for_pictures = kvm.clone();
    std::thread::spawn(move || fetch_pictures(kvm_for_pictures, for_pictures, wake, stop_pictures, skip_ways));

    let mut app = App {
        host,
        todo: Some(todo),
        shared,
        window: None,
        surface: None,
        frame: None,
        rect: (0, 0, 0, 0),
        held: Held::default(),
        cursor: None,
        wanted_move: None,
        focused: false,
        pictures: 0,
        since: Instant::now(),
        rate: 0,
        trouble: None,
        source: "",
        bytes: 0,
        megabits: 0.0,
        given_up: Vec::new(),
        dropped: None,
        ended: None,
        sharing: Sharing::new(kvm.clone(), event_loop.create_proxy()),
        on_the_box: false,
        full_title,
        sized_to_picture: false,
    };
    if kvm.shares_clipboard() {
        app.sharing.switch(true);
    } else if kvm.clipboard().is_some() {
        eprintln!("kvmdeck: clipboard not shared: it is switched off. The box under the picture switches it on");
    } else {
        eprintln!("kvmdeck: clipboard not shared. To share it, open the window with: --clipboard YOU@FAR-COMPUTER");
    }
    let ran = event_loop.run_app(&mut app);
    // However the window ended, nothing may stay down on the far computer: let go, then let the channel close.
    app.let_go();
    app.sharing.switch(false);
    stop.store(true, Ordering::SeqCst);
    drop(app.todo.take());
    // Wait for the channel to close properly, but not for ever: it may be in the middle of trying to reconnect.
    channel_done.recv_timeout(Duration::from_secs(3)).ok();
    ran.map_err(|e| format!("the window failed: {e}"))?;
    match app.ended.take() {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_far_computer_that_does_not_answer_is_tried_less_and_less_often_and_never_given_up() {
        let waits: Vec<u64> = [0, 1, 2, 5, 6, 7, 4000].iter().map(|failed| try_again_after(*failed).as_secs()).collect();
        assert_eq!(waits, [5, 10, 20, 160, 300, 300, 300]);
    }

    #[test]
    fn the_window_grows_to_a_larger_far_screens_own_size_when_it_fits() {
        // A Comet's 2560x1440 in the window as it opens, on a 3840x2560 screen: every dot of the picture shown.
        assert_eq!(size_to_grow_to((1280, 720), (2560, 1440), Some((3840, 2560))), Some((2560, 1440)));
        // Larger one way only: still the picture's own size.
        assert_eq!(size_to_grow_to((1280, 720), (1400, 600), Some((3840, 2160))), Some((1400, 600)));
        // Right up to the room left for the desktop's bars and the window's frame, and no further.
        assert_eq!(size_to_grow_to((1280, 720), (1520, 810), Some((1600, 900))), Some((1520, 810)));
        assert_eq!(size_to_grow_to((1280, 720), (1522, 810), Some((1600, 900))), None);
        assert_eq!(size_to_grow_to((1280, 720), (1520, 812), Some((1600, 900))), None);
    }

    #[test]
    fn the_window_stays_as_it_is_when_the_far_screen_is_smaller_or_would_not_fit() {
        assert_eq!(size_to_grow_to((1280, 720), (640, 480), Some((3840, 2560))), None, "a small far screen is shown larger, not in a small window");
        assert_eq!(size_to_grow_to((1280, 720), (1280, 720), Some((3840, 2560))), None, "already its own size");
        assert_eq!(size_to_grow_to((1280, 720), (2560, 1440), Some((1920, 1080))), None, "larger than the screen");
        assert_eq!(size_to_grow_to((1280, 720), (2560, 1440), None), None, "no screen known");
    }

    /// A decoded picture whose rows are followed by padding, as the decoder's are.
    struct Decoded {
        size: (usize, usize),
        planes: [Vec<u8>; 3],
    }

    const PADDING: usize = 3;

    fn decoded(size: (usize, usize), y: [u8; 8], u: [u8; 2], v: [u8; 2], padding: u8) -> Decoded {
        let padded = |plane: &[u8], width: usize| plane.chunks(width).flat_map(|row| [row, &[padding; PADDING]].concat()).collect();
        Decoded { size, planes: [padded(&y, size.0), padded(&u, size.0 / 2), padded(&v, size.0 / 2)] }
    }

    impl YUVSource for Decoded {
        fn dimensions(&self) -> (usize, usize) {
            self.size
        }
        fn strides(&self) -> (usize, usize, usize) {
            (self.size.0 + PADDING, self.size.0 / 2 + PADDING, self.size.0 / 2 + PADDING)
        }
        fn y(&self) -> &[u8] {
            &self.planes[0]
        }
        fn u(&self) -> &[u8] {
            &self.planes[1]
        }
        fn v(&self) -> &[u8] {
            &self.planes[2]
        }
    }

    const Y: [u8; 8] = [10, 20, 30, 40, 50, 60, 70, 80];

    #[test]
    fn a_picture_the_same_as_the_last_one_is_no_change() {
        let mut last = LastPicture::default();
        assert!(last.changes_to(&decoded((4, 2), Y, [100, 110], [120, 130], 0)), "the first picture is always new");
        assert!(!last.changes_to(&decoded((4, 2), Y, [100, 110], [120, 130], 0)));
        assert!(!last.changes_to(&decoded((4, 2), Y, [100, 110], [120, 130], 9)), "what lies past the end of a row is not the picture");
    }

    #[test]
    fn one_dot_of_brightness_or_colour_or_another_shape_is_a_change() {
        let mut last = LastPicture::default();
        let first = decoded((4, 2), Y, [100, 110], [120, 130], 0);
        last.changes_to(&first);
        for other in [
            decoded((4, 2), [10, 20, 30, 40, 50, 60, 70, 81], [100, 110], [120, 130], 0),
            decoded((4, 2), Y, [100, 111], [120, 130], 0),
            decoded((4, 2), Y, [100, 110], [120, 131], 0),
            decoded((2, 4), Y, [100, 110], [120, 130], 0),
        ] {
            assert!(last.changes_to(&other), "a change must be drawn");
            assert!(!last.changes_to(&other), "and is then the picture to compare with");
            assert!(last.changes_to(&first), "going back is a change too");
        }
    }

    /// A title when all is well: the best picture, at full speed, with the keyboard here.
    fn well<'a>() -> Title<'a> {
        Title {
            host: "office-kvm",
            full: false,
            size: Some((2560, 1440)),
            rate: 60,
            source: BEST,
            megabits: 1.04,
            given_up: &[],
            trouble: None,
            dropped: false,
            focused: true,
            clipboard: None,
        }
    }

    #[test]
    fn when_all_is_well_the_title_is_the_name_and_the_pictures_a_second() {
        assert_eq!(well().text(), "kvmdeck: office-kvm  |  60 pictures a second");
        // A clipboard that is shared is as it should be, so it adds nothing either.
        assert_eq!(Title { clipboard: Some(&Ok(())), ..well() }.text(), "kvmdeck: office-kvm  |  60 pictures a second");
    }

    #[test]
    fn the_title_grows_a_part_for_each_thing_that_is_not_as_it_should_be() {
        assert_eq!(Title { focused: false, ..well() }.text(), "kvmdeck: office-kvm  |  60 pictures a second  |  click here to use the far computer");
        assert_eq!(Title { dropped: true, ..well() }.text(), "kvmdeck: office-kvm  |  60 pictures a second  |  connection lost, trying again");
        // A dropped connection matters more than where the keyboard is.
        assert_eq!(Title { dropped: true, focused: false, ..well() }.text(), "kvmdeck: office-kvm  |  60 pictures a second  |  connection lost, trying again");
        let broken = Err("no such computer".to_string());
        assert_eq!(
            Title { clipboard: Some(&broken), ..well() }.text(),
            "kvmdeck: office-kvm  |  60 pictures a second  |  clipboard not shared: no such computer"
        );
        assert_eq!(
            Title { focused: false, clipboard: Some(&broken), ..well() }.text(),
            "kvmdeck: office-kvm  |  60 pictures a second  |  click here to use the far computer  |  clipboard not shared: no such computer"
        );
    }

    #[test]
    fn a_plainer_way_of_getting_the_picture_is_named_with_why() {
        // Asked for: it is named, with nothing to explain.
        assert_eq!(Title { source: "live JPEG", rate: 30, ..well() }.text(), "kvmdeck: office-kvm  |  30 pictures a second, live JPEG");
        // Fallen back to: the reasons follow, as they do in the full title.
        let given_up = ["no H.264: no frames came".to_string(), "no JPEG: the run ended".to_string()];
        assert_eq!(
            Title { source: "stills", rate: 4, given_up: &given_up, ..well() }.text(),
            "kvmdeck: office-kvm  |  4 pictures a second, stills (no H.264: no frames came; no JPEG: the run ended)"
        );
    }

    #[test]
    fn no_picture_is_said_the_same_way_short_or_in_full() {
        let asleep = format!("{}: its screen is asleep, off, or unplugged. A key pressed here may wake it (Shift is a safe one)", conn::NO_SIGNAL);
        for full in [false, true] {
            let keys = if full { "  |  keyboard and mouse go to the far computer" } else { "" };
            // Whether or not an earlier picture is still held, the trouble is what is said.
            for size in [None, Some((2560, 1440))] {
                assert_eq!(Title { full, size, trouble: Some(&asleep), ..well() }.text(), format!("kvmdeck: office-kvm  |  {asleep}{keys}"));
                assert_eq!(
                    Title { full, size, trouble: Some("the KVM has no picture right now"), ..well() }.text(),
                    format!("kvmdeck: office-kvm  |  no picture: the KVM has no picture right now{keys}")
                );
            }
            assert_eq!(Title { full, size: None, ..well() }.text(), format!("kvmdeck: office-kvm  |  waiting for the first picture{keys}"));
        }
    }

    #[test]
    fn the_full_title_says_everything() {
        assert_eq!(
            Title { full: true, clipboard: Some(&Ok(())), ..well() }.text(),
            "kvmdeck: office-kvm  |  2560x1440, 60 pictures a second, live H.264, 1.0 Mbit/s  |  keyboard and mouse go to the far computer  |  clipboard shared"
        );
        let given_up = ["no H.264: no frames came".to_string()];
        assert_eq!(
            Title { full: true, focused: false, source: "live JPEG", rate: 30, megabits: 12.26, given_up: &given_up, ..well() }.text(),
            "kvmdeck: office-kvm  |  2560x1440, 30 pictures a second, live JPEG, 12.3 Mbit/s (no H.264: no frames came)  |  click here to use the far computer"
        );
    }
}
