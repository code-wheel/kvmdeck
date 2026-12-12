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
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::PhysicalKey;
use winit::window::{Window, WindowId};

use crate::conn::{self, Channel, Kvm};
use crate::input::{self, Held};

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
    /// News of the shared clipboard: working, or why not.
    Clipboard(Result<(), String>),
}

#[derive(Default)]
struct Shared {
    frame: Option<Frame>,
    trouble: Option<String>,
    /// The picture comes as a live run, not as stills asked for one by one.
    live: bool,
}

/// How one stretch of the live channel ended.
enum Ended {
    WindowClosed,
    Broke(String),
}

/// Sends what the window hands over, and listens so the server's own messages (and its "are you there"
/// checks) are answered. Returns when the window closes or the connection breaks.
fn carry(socket: &mut Channel, todo: &Receiver<String>) -> Ended {
    loop {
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
    let mut decoder = zune_jpeg::JpegDecoder::new(jpeg);
    let rgb = decoder.decode().map_err(|e| format!("the picture could not be read: {e}"))?;
    let info = decoder.info().ok_or("the picture has no size")?;
    let (width, height) = (info.width as u32, info.height as u32);
    if width == 0 || height == 0 || rgb.len() != (width * height * 3) as usize {
        return Err("the picture is not in a form kvmdeck can draw".into());
    }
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
    /// `none_here`: the KVM plainly has no live picture to give, so there is no point asking again.
    Broke {
        showed_pictures: bool,
        none_here: bool,
        why: String,
    },
}

/// Shows the KVM's live picture for as long as it comes.
fn show_live(kvm: &Kvm, publish: &impl Fn(Result<Frame, String>, bool) -> bool, stop: &AtomicBool) -> Live {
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
    let mut showed_pictures = false;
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
                picture = newest.news.wait_timeout(picture, Duration::from_millis(200)).unwrap().0;
            }
        };
        let frame = match next {
            None => {
                newest.unwanted.store(true, Ordering::SeqCst);
                return Live::Stopped;
            }
            Some(jpeg) => jpeg.and_then(|jpeg| decode(&jpeg)),
        };
        match frame {
            Ok(frame) => {
                showed_pictures = true;
                if !publish(Ok(frame), true) {
                    newest.unwanted.store(true, Ordering::SeqCst);
                    return Live::Stopped;
                }
            }
            Err(why) => {
                newest.unwanted.store(true, Ordering::SeqCst);
                return Live::Broke { showed_pictures, none_here: false, why };
            }
        }
    }
}

/// Keeps the window's picture fresh. First choice is the KVM's live picture. A KVM that has none, or whose
/// live picture never starts, is asked for one still after another instead.
fn fetch_pictures(kvm: Arc<Kvm>, shared: Arc<Mutex<Shared>>, wake: EventLoopProxy<Wake>, stop: Arc<AtomicBool>) {
    // Hand a picture (or the reason there is none) to the window. False when the window is gone.
    let publish = |result: Result<Frame, String>, live: bool| -> bool {
        {
            let mut shared = shared.lock().unwrap();
            shared.live = live;
            match result {
                Ok(frame) => {
                    shared.frame = Some(frame);
                    shared.trouble = None;
                }
                Err(why) => shared.trouble = Some(why),
            }
        }
        wake.send_event(Wake::Picture).is_ok()
    };
    let mut tries_with_no_picture = 0;
    while tries_with_no_picture < 3 {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        match show_live(&kvm, &publish, &stop) {
            Live::Stopped => return,
            Live::SignedOut(why) => {
                wake.send_event(Wake::Lost(why)).ok();
                return;
            }
            Live::Broke { showed_pictures, none_here, why } => {
                tries_with_no_picture = if showed_pictures {
                    0
                } else if none_here {
                    3
                } else {
                    tries_with_no_picture + 1
                };
                if tries_with_no_picture < 3 {
                    if !publish(Err(why), true) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }
    }
    while !stop.load(Ordering::SeqCst) {
        let began = Instant::now();
        let still = kvm.snapshot().and_then(|jpeg| decode(&jpeg));
        let failed = still.is_err();
        if let Err(why) = &still {
            if why.starts_with(conn::SIGNED_OUT) {
                wake.send_event(Wake::Lost(why.clone())).ok();
                return;
            }
        }
        if !publish(still, false) {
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
    live: bool,
    /// The live channel is down, and why. Nothing typed reaches the far computer until it is back.
    dropped: Option<String>,
    /// Why it ended, when that was not the user's choice.
    ended: Option<String>,
    /// The shared clipboard, when one is set up: working, or why not.
    clipboard: Option<Result<(), String>>,
}

const BAR: u32 = 0x0020_2020;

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
        let picture = match (&self.frame, &self.trouble) {
            (_, Some(why)) => format!("no picture: {why}"),
            (Some(frame), None) => {
                format!("{}x{}, {} pictures a second, {}", frame.width, frame.height, self.rate, if self.live { "live" } else { "stills" })
            }
            (None, None) => "waiting for the first picture".to_string(),
        };
        let keys = match (&self.dropped, self.focused) {
            (Some(_), _) => "connection lost, trying again",
            (None, true) => "keyboard and mouse go to the far computer",
            (None, false) => "click here to use the far computer",
        };
        let clipboard = match &self.clipboard {
            None => String::new(),
            Some(Ok(())) => "  |  clipboard shared".to_string(),
            Some(Err(why)) => format!("  |  clipboard not shared: {why}"),
        };
        window.set_title(&format!("kvmdeck: {}  |  {picture}  |  {keys}{clipboard}", self.host));
    }

    fn place_picture(&mut self) {
        let Some(window) = &self.window else { return };
        let size = window.inner_size();
        self.rect = match &self.frame {
            Some(frame) => input::picture_rect((size.width, size.height), (frame.width, frame.height)),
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
                // Which dot of the picture each column of the window shows.
                let columns: Vec<usize> = (0..rw as u64).map(|x| (x * frame.width as u64 / rw as u64) as usize * 3).collect();
                for y in 0..size.height {
                    let row = &mut buffer[y as usize * across..(y as usize + 1) * across];
                    if y < ry || y >= ry + rh {
                        row.fill(BAR);
                        continue;
                    }
                    let line = ((y - ry) as u64 * frame.height as u64 / rh as u64) as usize * frame.width as usize * 3;
                    row[..rx as usize].fill(BAR);
                    for (x, column) in columns.iter().enumerate() {
                        let dot = &frame.rgb[line + column..line + column + 3];
                        row[rx as usize + x] = (dot[0] as u32) << 16 | (dot[1] as u32) << 8 | dot[2] as u32;
                    }
                    row[(rx + rw) as usize..].fill(BAR);
                }
            }
            _ => buffer.fill(BAR),
        }
        buffer.present().ok();
    }
}

impl ApplicationHandler<Wake> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes = Window::default_attributes().with_title(format!("kvmdeck: {}", self.host)).with_inner_size(LogicalSize::new(1280.0, 720.0));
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
            Wake::Clipboard(news) => {
                self.clipboard = Some(news);
                self.retitle();
            }
            Wake::Picture => {
                if crate::STOP.load(Ordering::SeqCst) {
                    return self.finish(event_loop);
                }
                let (frame, trouble, live) = {
                    let mut shared = self.shared.lock().unwrap();
                    (shared.frame.take(), shared.trouble.clone(), shared.live)
                };
                let changed = trouble != self.trouble || live != self.live || (frame.is_some() && self.frame.is_none());
                self.live = live;
                self.trouble = trouble;
                if let Some(frame) = frame {
                    self.frame = Some(frame);
                    self.pictures += 1;
                }
                if self.since.elapsed() >= Duration::from_secs(1) {
                    self.rate = self.pictures;
                    self.pictures = 0;
                    self.since = Instant::now();
                    self.retitle();
                } else if changed {
                    self.retitle();
                }
                self.place_picture();
                if let Some(window) = &self.window {
                    window.request_redraw();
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
                if let Some(to) = self.over_picture() {
                    self.wanted_move = Some(to);
                }
            }
            WindowEvent::CursorLeft { .. } => self.cursor = None,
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
/// `clipboard`: the command that starts the clipboard helper on the far computer, when sharing is set up.
pub fn run(host: &str, clipboard: Option<String>) -> Result<(), String> {
    let kvm = Kvm::open(host)?;
    if !kvm.knows_certificate() {
        return Err(format!("{host} is not known yet. Run: kvmdeck login {host}"));
    }
    let kvm = Arc::new(kvm);
    let (socket, _) = kvm.channel(true)?;
    let event_loop = EventLoop::<Wake>::with_user_event().build().map_err(|e| format!("cannot open a window here: {e}"))?;
    let (todo, waiting) = mpsc::channel();
    let shared = Arc::new(Mutex::new(Shared::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let (wake, for_channel) = (event_loop.create_proxy(), kvm.clone());
    let (done, channel_done) = mpsc::channel();
    std::thread::spawn(move || keep_channel(for_channel, socket, waiting, wake, done));
    let (wake, for_pictures, stop_pictures) = (event_loop.create_proxy(), shared.clone(), stop.clone());
    std::thread::spawn(move || fetch_pictures(kvm, for_pictures, wake, stop_pictures));

    let mut app = App {
        host: host.to_string(),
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
        live: false,
        dropped: None,
        ended: None,
        clipboard: None,
    };
    // The shared clipboard is an extra: if it cannot start, the window works all the same and says why.
    let wake = event_loop.create_proxy();
    let tell = move |news: Result<(), String>| {
        wake.send_event(Wake::Clipboard(news)).ok();
    };
    let _sharing = clipboard.and_then(|command| match crate::share::start(&command, tell.clone()) {
        Ok(sharing) => Some(sharing),
        Err(why) => {
            tell(Err(why));
            None
        }
    });
    let ran = event_loop.run_app(&mut app);
    // However the window ended, nothing may stay down on the far computer: let go, then let the channel close.
    app.let_go();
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
