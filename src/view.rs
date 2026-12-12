//! The window: the far screen's picture, with your keyboard and mouse going to the far computer while the
//! window has the keyboard. Three threads: this one draws and listens to you, one keeps the live channel
//! and sends what you do, one fetches pictures.

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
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
    /// The connection is gone, and why.
    Lost(String),
}

#[derive(Default)]
struct Shared {
    frame: Option<Frame>,
    trouble: Option<String>,
}

/// Keeps the live channel: sends what the window hands it, and listens so the server's own messages
/// (and its "are you there" checks) are answered. Ends when the window drops its end of `todo`.
fn keep_channel(mut socket: Channel, todo: Receiver<String>, wake: EventLoopProxy<Wake>) {
    conn::quick_reads(&mut socket);
    let lost = |why: String| {
        wake.send_event(Wake::Lost(why)).ok();
    };
    loop {
        loop {
            match todo.try_recv() {
                Ok(text) => {
                    if let Err(e) = socket.send(Message::Text(text)) {
                        return lost(format!("the connection to the KVM broke: {e}"));
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // The window is closing. It let go of everything just before; give the server a moment
                    // to act on that (it throws away what is still waiting when a session closes).
                    std::thread::sleep(conn::LINGER);
                    socket.close(None).ok();
                    socket.flush().ok();
                    return;
                }
            }
        }
        match socket.read() {
            Ok(Message::Close(_)) => return lost("the KVM closed the connection".into()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return lost(format!("the connection to the KVM broke: {e}")),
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

/// Fetches pictures one after another, as fast as the KVM hands them out.
fn fetch_pictures(kvm: Kvm, shared: Arc<Mutex<Shared>>, wake: EventLoopProxy<Wake>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        let began = Instant::now();
        match kvm.snapshot().and_then(|jpeg| decode(&jpeg)) {
            Ok(frame) => {
                let mut shared = shared.lock().unwrap();
                shared.frame = Some(frame);
                shared.trouble = None;
            }
            Err(why) if why.starts_with(conn::SIGNED_OUT) => {
                wake.send_event(Wake::Lost(why)).ok();
                return;
            }
            Err(why) => {
                shared.lock().unwrap().trouble = Some(why);
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        if wake.send_event(Wake::Picture).is_err() {
            return; // the window is gone
        }
        std::thread::sleep(Duration::from_millis(15).saturating_sub(began.elapsed()));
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
    /// Why it ended, when that was not the user's choice.
    ended: Option<String>,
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
            (Some(frame), None) => format!("{}x{}, {} pictures a second", frame.width, frame.height, self.rate),
            (None, None) => "waiting for the first picture".to_string(),
        };
        let keys = if self.focused { "keyboard and mouse go to the far computer" } else { "click here to use the far computer" };
        window.set_title(&format!("kvmdeck: {}  |  {picture}  |  {keys}", self.host));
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
            Wake::Picture => {
                if crate::STOP.load(Ordering::SeqCst) {
                    return self.finish(event_loop);
                }
                let (frame, trouble) = {
                    let mut shared = self.shared.lock().unwrap();
                    (shared.frame.take(), shared.trouble.clone())
                };
                let changed = trouble != self.trouble || (frame.is_some() && self.frame.is_none());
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
pub fn run(host: &str) -> Result<(), String> {
    let kvm = Kvm::open(host)?;
    if !kvm.knows_certificate() {
        return Err(format!("{host} is not known yet. Run: kvmdeck login {host}"));
    }
    let (socket, _) = kvm.channel(true)?;
    let event_loop = EventLoop::<Wake>::with_user_event().build().map_err(|e| format!("cannot open a window here: {e}"))?;
    let (todo, waiting) = mpsc::channel();
    let shared = Arc::new(Mutex::new(Shared::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let wake = event_loop.create_proxy();
    let channel = std::thread::spawn(move || keep_channel(socket, waiting, wake));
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
        ended: None,
    };
    let ran = event_loop.run_app(&mut app);
    // However the window ended, nothing may stay down on the far computer: let go, then let the channel close.
    app.let_go();
    stop.store(true, Ordering::SeqCst);
    drop(app.todo.take());
    channel.join().ok();
    ran.map_err(|e| format!("the window failed: {e}"))?;
    match app.ended.take() {
        Some(why) => Err(why),
        None => Ok(()),
    }
}
