# kvmdeck roadmap

A native client for PiKVM-style remote KVMs. First target: the GL.iNet Comet, on Linux.

## Why

The Comet is used through a web page. On our Linux desktops that page kept losing keys: letters that
repeated by themselves, keys that stopped working, a mouse that needed a page reload. A morning of hunting
did not find the cause. A small native client that we can test end to end seemed the better path.

## What we checked before starting (December 2026)

- **GL.iNet's own app is for Windows and macOS.** Their forum has an open request for a Linux desktop app.
- **We found no native PiKVM desktop client.** PiKVM's native route is VNC.
  Both of these come from one search each, not a market study.
- **The Comet's server is open source** (github.com/gl-inet/glkvm, GPL-3.0, a fork of PiKVM's kvmd, version 4.16).
  The web page it serves is a separate build whose source is not in that repo.
- **The server speaks PiKVM's documented interface.** Without signing in, a Comet answers 401 on
  `/api/auth/check`, `/api/ws`, `/api/hid`, `/streamer/stream`, `/streamer/snapshot`, `/janus/ws`, and 404 on a
  made-up path. From its source: sign-in is `POST /api/auth/login` (user, passwd, expire) and gives a token;
  the token is taken as the `auth_token` cookie, a `Token` header or a query value; keys, mouse buttons,
  moves and wheel go over `/api/ws` as JSON or small binary frames; `/api/hid/print` types text server-side.

## What the server's code says about keys (shapes our design)

- **Every session that opens or closes wipes all key state.** `_on_ws_opened` and `_on_ws_closed` both call
  `clear_events()`: keys held are let go and key events still waiting are thrown away. Its comments call this
  a guard against stuck keys. So a second viewer joining or leaving can drop keys someone else is typing,
  and so can kvmdeck: `type`, `key` and `release` each open and close a session. kvmdeck waits 150 ms after
  its last key before closing, so its own tail is not thrown away.
- **The web page does not send keys the way we do.** They go over a WebRTC data channel to a helper on the
  Comet (`gl-pion`), which passes them to the server through a private door (`/hid/ws`). We use the
  documented `/api/ws`. So a fault in that data-channel path would not be ours.
- **A key event can carry "finish":** the server then lets go of a plain key itself, right after pressing
  it. Not used yet. It is a way to make typed text immune to a lost release.

## A stuck key, seen live

While typing through the web page we caught one: for over a minute the controlled computer saw a letter key
held down on the Comet's USB keyboard, with nobody holding it. A press had gone out through the Comet and
its release never did. It may be the same thing as the open stuck-key report on the Comet's repo (#52).
**Not known yet: whether the web page's path or the server loses the release.** If it is the server, our
client inherits it and the fix belongs in the server, which is open source. The live suite is the first
data on that: it counts keys never let go.

## Decisions

- **Rust, one crate, few dependencies.** Blocking code and threads; no async runtime yet. No system
  libraries, so it builds on a machine with Rust and nothing else.
- **The KVM's self-made certificate is remembered on first sign-in** and any other is refused after that,
  before a password or a key is sent. No "ignore certificate errors" switch.
- **The password is never kept.** Sign-in asks for it without echo (or reads it from standard input for
  scripts) and keeps the session token only (`~/.config/kvmdeck/HOST.token`, mode 600, folder mode 700).
- **A sign-in belongs to the KVM, not to the name typed.** One KVM can have a short name, a long name and an
  address. Under a name with nothing kept, kvmdeck looks at the certificate presented there (sending no
  password, token or key). If it is one remembered under another name, and the KVM proves it holds that
  certificate's key, that sign-in is used, on connections that accept that certificate only. Nothing new is
  kept. Signing in under the second name renews the one sign-in. With no sign-in kept at all, nothing is
  sent.
- **A sign-in is kept from running out.** A Comet ends a sign-in 12 hours after it was made (its
  `auth.expire`), whatever time the sign-in asks for, and keeps sign-ins only in memory, so a restart ends them
  all. Seen live: one made at 20:19 was gone by 08:46. Its code starts the 12 hours again only when the live
  channel's "still here" (the server's own ping, one byte) arrives with less than 6 left; the sign-in check
  does not. So every live channel says it as it opens, an open window every 10 minutes, and `kvmdeck keep`
  does nothing else, for a timer to run. Tested against the stand-in, which ends its sign-ins the same way.
- **Keys are sent as the server's JSON events,** the form PiKVM documents.
- **A character we cannot type stops the whole text.** Nothing is dropped silently.
- **No key is left down.** Stopped part-way (Ctrl+C, or asked to end), kvmdeck lets go of what it holds.
- **Apache-2.0.** The client is written from the documented interface. It holds no code from the server.
- **The title bar says only what is out of the ordinary.** Said in full it runs to over a hundred
  letters. When all is well it is the KVM's name and the pictures a second; each thing that is not as it
  should be adds a part. `--full-title` says everything, and the window's tests use it to read the window's
  state.
- **The icon reaches a desktop two ways.** The window carries it (`_NET_WM_ICON` on X11), and its class and
  app id are `kvmdeck`. GNOME goes by a desktop entry matched on that class instead (the window library of
  GNOME 46 has no function left that reads a window's own icon), so `kvmdeck view` keeps a hidden entry and
  the picture in the user's data folder. The tests show the window carrying the icon and the class, and the
  entry being valid and found by the desktop's own library.
  *Seen on a real desktop on 2026-12-13 (GNOME 46 on X11, Ubuntu's dock), with the released `0.1.2-dev`: a
  window with kvmdeck's class was read back from the dock as `kvmdeck` with the icon, and the owner saw it on
  the real window. On the first run there the icon was missing on the first two tries and showed some minutes
  later, with nothing changed in between; the cause was not established. GNOME Shell reads a new entry about
  five seconds after it is written (`DEFAULT_TIMEOUT_SECONDS` in its `shell-app-cache.c`), and by its source
  it then looks again at windows that are already open; that was not watched happening. Not yet seen:
  anything at all on a Wayland desktop, where the entry is the only way.*

## Open

- **The H.264 decoder.** kvmdeck builds OpenH264 from its source (BSD licence) into the program. Cisco pays
  the H.264 patent fees only for the ready-made copies of OpenH264 that Cisco itself hands out, not for
  copies built from source. Before a real release, decide: keep building it in, load Cisco's ready-made
  copy at run time, or use the decoder the desktop already has.

## Tests

- `cargo test`: 71 unit tests, and 32 end-to-end tests that run the real program against a stand-in KVM
  server on the same machine over real TLS, HTTP and WebSocket (`tests/e2e.rs`). No device needed.
- `e2e/view-test.sh`: the window, end to end, on private hidden screens (Xvfb). Real key presses, mouse
  moves and clicks go into the real window; the stand-in writes down what reaches it; a screenshot checks
  the picture; a second private screen stands in for the far computer's desktop. 24 tests. They cover:
  the live picture, and stills when a KVM has no live picture; a plain key, a held key (one press, not
  many), Shift around a key; the mouse at the middle, the corners and off-centre points, a click, the
  wheel; keys and buttons let go when another window takes the keyboard; a key already down when the
  keyboard comes back; closing with a key held; a stop from outside; a sign-in that ran out; a dropped
  connection that comes back, with nothing typed before or during the drop turning up after it; the
  shared clipboard both ways, remembered, switched off and on by its box, tried again when the far computer
  comes back, and failing without taking the window down; and a
  far computer that sends no picture, at the start (said so, and a key pressed in the window wakes it) and
  part-way (said so, the window goes dark, and the picture comes back by the same way); and video marked
  the way a real Comet's is, which must play steadily.
- **The stand-in's video was not like a Comet's, and that hid a fault.** Its encoder (like a PiKVM's) makes
  Baseline video and leaves each picture's number out. A real Comet sends High profile and numbers its
  pictures in twos, and the decoder treats that differently (see Live video, below). The stand-in can now
  mark its video the Comet's way (`comet_video`), with the pictures themselves unchanged. With that on,
  the code as it was fails just as it did on the device: three pictures, then the same two decoder errors.
- **Do the tests catch real faults?** We put 38 deliberate faults into the client one at a time. Each made
  a test fail. A few slipped through at first; the tests were tightened until they did not.
- **Are the tests steady?** One was not: it failed about one run in three when the machine was busy. The
  cause was in the test (two tests could grab the same network port). After the fix, 50 runs under load
  passed.
- `kvmdeck report HOST` is the tool for the question the tests cannot answer: what does this KVM really
  send? It asks for the standard video as the window does, then tries each way of getting the picture for
  a few seconds and writes down what came (how many frames, H.264 or H.265, whether the stream header is
  there, whether the built-in decoder reads it, the KVM's own settings). `--type-it` types the report on
  the far computer through the KVM, for when nothing can be copied across.
- `e2e/judge.sh`: on the computer the KVM controls, says what the KVM's keyboard really typed, character
  by character, and which keys were never let go. `e2e/judge-test.sh` tests it with generated keys: 12 cases.
- `e2e/live.sh HOST`: the live suite with no hands. kvmdeck types through the real KVM and the judge counts.
  Parts: let go of every key; a plain line and every symbol at the usual speed; stopped part-way; then how
  fast it can go. **Not run yet on a real device.**
- `e2e/one-command.sh HOST 'COMMAND'`: one command typed into a terminal on the far computer, looking at
  the far screen before each step and asking. Tested against the stand-in, whose far desktop opens a
  terminal on Ctrl+Alt+T and closes it on `exit` (`tests/one_command.rs`, run by `e2e/view-test.sh`). Four
  tests: each key goes out only after the look before it says yes, and the desktop is left as found; a no
  at the first look sends no key; a far screen that keeps changing is left alone without asking; when no
  terminal comes up, nothing is typed. **Not run yet on a real device** (the same steps were done once by
  hand).

## Stages

1. **Keys in, no browser.** *Built. Sign-in works on a real Comet; the live suite has not been run yet.*
   `login`, `cert`, `check`, `type`, `key` (one key, or several pressed together), `release`. Checked
   against a real Comet without signing in: the fingerprint we see equals openssl's; a wrong remembered
   certificate is refused; a bad token is turned away on both the check and the live channel; nothing is
   sent before a sign-in.
2. **The window.** *Built against the stand-in server. First run on a real Comet, from a Linux desktop: it
   worked (sign-in, picture from stills, keyboard, mouse). No measurements yet.*
   `kvmdeck view HOST`: the far screen's picture, with keyboard and mouse going to the far computer while
   the window has the keyboard. One long-lived session. Every key and button that is down is let go when
   the window loses the keyboard, closes, or is stopped. Keys are sent by position. A key already down
   when the window gets the keyboard is not passed on.
3. **Live video.** *Built against the stand-in server, which sends real H.264. On a real Comet
   (2026-12-13, far screen 2560x1440 at 60): H.264 shows at a steady 60 pictures a second, about 1 Mbit/s
   on a still desktop; stills work; the run of JPEGs does not (see Known gaps). The test build 0.1.1-dev,
   the first released with version 0.9 of the decoder library, was used there live the same day: 60
   pictures a second by its title bar. Nothing else was measured in that run, its colours included.*
   **What it took on the real Comet.** Its H.264 is High profile, level 5.0, with its key frame kept as a
   long-term reference and its pictures numbered in twos. For anything but Baseline, OpenH264 holds one
   picture back, and with that numbering it never lets it go by itself. The decoder's wrapper took it out
   ("flushed") after every frame, and each flush left one of the decoder's four picture slots marked busy
   for good. So the fifth frame after every key frame got "out of memory", the decoder started over, and
   nothing could be read until the next key frame: two pictures a second, and "the KVM's video cannot be
   read" flickering in the title. Now the decoder is never flushed. Each picture comes out when the next
   frame goes in: one frame later, which on a Comet is a sixtieth of a second, since it sends frames even
   when the screen is still. Found with `kvmdeck report`, a capture of the frames, and the decoder's own log.
   Those pictures of a still screen are compared with the last one as they leave the decoder: one that is the
   same is counted for the title and goes no further, and at its own size a picture is copied, not weighed.
   (Drawing each of them again took an open window about a whole core, 2026-12-25.)
   Three ways, best first. **H.264** over the KVM's own route for it (`/api/media/ws`): one frame a message,
   decoded here with OpenH264; a small fraction of the bytes of the others. **The run of JPEGs**
   (`/streamer/stream`, as uStreamer sends it): one thread only reads, so pictures never pile up unread, and
   the newest is drawn. **Stills** (`/api/streamer/snapshot`), asked for one after another. A way the KVM
   does not have, or that never shows a picture in three tries, is given up on, and the title and the
   terminal say why. The title also shows pictures a second and, with `--full-title`, megabits a second.
   Two things about GL.iNet KVMs, both read in their open server code and both done by their own web page
   before it uses these routes, and so by us (`set_params?gl_webrtc=false&video_format=0`). By default the
   KVM runs its own video pipeline for its web page, and while that is on the standard video program is
   not running at all: no H.264 route, no run of JPEGs, and no stills either (seen 2026-12-16; held to
   `--picture stills`, the window now switches too). Its WebRTC client then answers for the video program:
   `online` false with the resolution coming in, which is not "no picture" (see below). And it can be left encoding H.265,
   which keeps the H.264 route silent. Switching affects a web page open on the same KVM, so close that
   page while kvmdeck is in use. A way that connects and shows nothing for 10 seconds is given up on,
   with what was seen. `--picture jpeg` or
   `--picture stills` holds the window to a plainer way by hand.
   **One look, for a script or an agent:** `kvmdeck look HOST FILE` writes one still of the far screen, in
   its own colours, to a file only its owner can read. A still is the latest picture of the KVM's video
   program, which runs only while some viewer asks for the picture (read in a Comet's server code: with
   nobody watching, every still is "no picture"). So a look watches as a viewer does: it opens the live
   channel asking for the picture and holds it until it has its still. On a Comet that lets go of any
   key held down, as anything connecting does. A Comet showing its own video for its web page is switched
   to its standard video for the look, and back after; it is never switched just to find out that no
   picture comes in. *On a real Comet (2026-12-16, 2560x1440):* 0.8 seconds with its standard video
   already on, 4.4 with its own video on (the first still 2.1 seconds after the switch), and back on its
   own video after; the far screen's text reads clearly.
   **When the far computer sends the KVM no picture** (its screen asleep, off, or unplugged), every one of
   these ways is up and has nothing to give. That happened on a real Comet: the report showed
   `source: {"online":false,"real_resolution":"no_signal"}`, no frames, 502 for the run of JPEGs and no
   stills, and the window was blank with no reason. Now the window asks the KVM, says so in its title and
   in the terminal, goes dark, and waits, giving up on no way of getting the picture. When the picture is
   back it carries on by the way it was using. `kvmdeck report` ends with the same plain line. Nothing is
   pressed on the far computer to find out or to wake it: a key pressed in the window does that.
   *Built against the stand-in server, from that one real report. Not yet seen on a real Comet.*
4. **Staying connected.** *Built against the stand-in server.* When the live channel drops, the window stays,
   says so in its title, and opens a new session by itself. What was held before the drop is forgotten
   (the server lets go of it when a session ends) and what is typed during it is thrown away.
5. **Shared clipboard.** *Built; tested with two private screens standing in for the two computers.*
   Copy on one computer, paste on the other, both ways, any text. A KVM has no channel for this, so the
   window starts a helper (`kvmdeck clip-agent`) on the far computer over ssh and the two ends tell each
   other when their clipboard's text changes. A strip under the picture has a box that switches it off and on
   (`src/strip.rs`); it needs the far computer's address once, from the command line. At the start the near
   side's text wins, so the two do not swap. Nothing is typed. The helper finds the far desktop by itself
   (checked on a real GNOME X11 desktop).
   Not yet run between two real computers. Wayland-only far desktops may not let a helper read the
   clipboard; not tried.
6. **Later.** Taking the keys the desktop keeps (Alt+Tab, Super) inside the window, paste text, power
   buttons, two-step sign-in, a real PiKVM to test against, packaging, and more than one KVM: the sign-in,
   certificate and clipboard setting are already kept per KVM, but two real ones have not been tried.

## Known gaps

- The judge reads X11 only. On a Wayland desktop it cannot listen this way.
- The judge does not know about Caps Lock: with it on at the far PC, letters come out in capitals.
- rustls marks its `ring` provider deprecated (no post-quantum key exchange). We allow that warning on one
  line. Move to the newer provider later.
- Two-step sign-in is refused with a message, not handled.
- `type` knows the US layout only. (The window sends keys by position, so it does not care.)
- The window is tested on X11. On Wayland it should work the same but has not been tried.
- The wheel's direction on the far computer is taken from the server's code and has not been checked on a
  real device. A wheel click made by a test tool arrives as two steps; a real wheel should arrive as one.
- Keys the desktop keeps for itself (Alt+Tab, Super) cannot be typed into the window. From a terminal:
  `kvmdeck key HOST AltLeft+Tab`.
- "The far computer sends no picture" is only said when the KVM says it. A Comet showing its own video was
  seen to say what comes in (`real_resolution`) but not with no picture coming in: taken to say
  "no_signal" then, as its video program does. If it says something else, a look waits 6 seconds and says
  "the KVM has no picture right now".
- Whether a real Comet's run of JPEGs ends or just goes quiet when the far screen goes off part-way is not
  known. If it goes quiet, the window takes up to 10 seconds to say so on that way.
- **The run of JPEGs does not work on a real Comet as we ask for it.** With its video set to H.264, the
  route we take JPEGs from (`/streamer/stream`) answers with `video/h264`. `kvmdeck report` says so, and
  `--picture jpeg` ends on stills there. What the Comet wants in order to send JPEGs is not yet known.
- A picture that is not Baseline shows one frame late. A KVM that sent such video only when the screen
  changed would show each change when the next one came. None is known: a Comet sends 60 frames a second
  with the screen still, and a PiKVM sends Baseline, which is not held back. If one turns up, ask it for
  a key frame when its video pauses: that pushes the held picture out.
- **The live keyboard suite cannot run as it is written.** `e2e/live.sh` runs on the computer the KVM
  controls and calls the KVM from there. Where the KVM can only be reached from another computer, the
  typing has to come from that one and the counting (`e2e/judge.sh`) still has to happen on the controlled
  one. It needs a way to run the two halves on two computers. The keyboard has still never been measured
  on a real Comet.
- **The live video's colours follow one fixed formula, not what the video declares.** The decoder library
  turns each picture to RGB as limited-range BT.601 (black at 16, white at 235, stretched to 0 and 255).
  Until its version 0.9 it took video as full range, so limited-range video looked a little washed out.
  **A real Comet sends limited range** (measured 2026-12-13, far screen 2560x1440). Its stream header
  declares nothing about colour. On a real desktop, a plain black square came out at 16 and a plain white
  bar at about 235, in a still and in the video alike. So the formula now in use is the right one for a
  Comet, as it is for the stand-in. A KVM that sent full-range video would be shown with its darkest and
  lightest parts clipped, whether or not it said so: reading the header and doing this step ourselves
  would fix that. Whether a Comet's colours follow BT.601 or BT.709 is not measured (the header does not
  say, and a still cannot tell, since it is made from the same numbers).
- **Stills and the run of JPEGs are read as limited range too**, by the same fixed formula as the video:
  a Comet's carry the same limited-range numbers as its video, in a JPEG that says nothing of its range
  (measured 2026-12-13 and again 2026-12-16: the bright end stopped at about 235). Read as full range
  they looked washed out (black as dark grey, white as light grey). So the window's stills and `look`
  stretch them to full range. A KVM that sent full-range JPEGs would lose its darkest and lightest shades
  there, as with the video.
- A key frame at 2560x1440 takes about 32 ms to decode here, twice what 60 pictures a second allows. A
  Comet sends about one a second, so one picture a second arrives a frame late. Not noticed by eye.
