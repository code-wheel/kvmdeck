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
- **Keys are sent as the server's JSON events,** the form PiKVM documents.
- **A character we cannot type stops the whole text.** Nothing is dropped silently.
- **No key is left down.** Stopped part-way (Ctrl+C, or asked to end), kvmdeck lets go of what it holds.
- **Apache-2.0.** The client is written from the documented interface. It holds no code from the server.

## Tests

- `cargo test`: 11 unit tests, and 12 end-to-end tests that run the real program against a stand-in KVM
  server on the same machine over real TLS, HTTP and WebSocket (`tests/e2e.rs`). No device needed.
  We put twelve deliberate faults into the client one at a time; each made a test fail.
- `e2e/judge.sh`: on the computer the KVM controls, says what the KVM's keyboard really typed, character
  by character, and which keys were never let go. `e2e/judge-test.sh` tests it with generated keys: 12 cases.
- `e2e/live.sh HOST`: the live suite with no hands. kvmdeck types through the real KVM and the judge counts.
  Parts: let go of every key; a plain line and every symbol at the usual speed; stopped part-way; then how
  fast it can go. **Not run yet on a real device.**

## Stages

1. **Keys in, no browser.** *Built; the first run on a real Comet is pending.*
   `login`, `cert`, `check`, `type`, `key`, `release`. Checked against a real Comet without signing in: the
   fingerprint we see equals openssl's; a wrong remembered certificate is refused; a bad token is turned
   away on both the check and the live channel; nothing is sent before a sign-in.
2. **Picture out.** The `/streamer/stream` picture (motion JPEG) in a window. Pure-Rust decode and window.
3. **The real client.** Keyboard and mouse taken in that window. Every key that is down is let go when the
   window loses the keyboard, modifiers included. Physical keys are sent by position, not by character.
   One long-lived session, so the server's wipe on open and close does not bite.
4. **Later.** H.264 picture, paste text, power buttons, two-step sign-in, more than one KVM, a real PiKVM
   to test against, packaging, and tests that run on every push.

## Known gaps

- The judge reads X11 only. On a Wayland desktop it cannot listen this way.
- The judge does not know about Caps Lock: with it on at the far PC, letters come out in capitals.
- rustls marks its `ring` provider deprecated (no post-quantum key exchange). We allow that warning on one
  line. Move to the newer provider later.
- Two-step sign-in is refused with a message, not handled.
- US layout only.
