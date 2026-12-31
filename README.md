# kvmdeck

<img src="assets/icon-256.png" width="72" align="right" alt="kvmdeck's icon: two screens, one in front of the other">

Reach a computer through a PiKVM-style remote KVM, with no browser.

First target: the GL.iNet Comet, on Linux. Its maker ships desktop apps for Windows and macOS. On Linux
you get a web page. kvmdeck is a small native program that talks to the KVM's own server directly.

kvmdeck is an independent project. It is not made, endorsed or supported by GL.iNet or by PiKVM; their
names are used here only to say what it works with. Problems with kvmdeck belong in this repository's
issues, not with them.

## Status: early

- **Works today:** sign in; a window with the far screen's picture and your keyboard and mouse; type text;
  tap keys by name; let go of stuck keys.
- **The picture is the KVM's H.264 video** when it has that, else its run of JPEGs, else one still after
  another. See [ROADMAP.md](ROADMAP.md).
- **The title bar is short when all is well:** the KVM's name and how many pictures a second. It grows a
  part for each thing that is not as it should be: a plainer way of getting the picture is in use (and
  why), the keyboard is elsewhere, the connection dropped, the clipboard cannot be shared. `--full-title`
  says everything there all the time: the picture's size, how it comes, megabits a second.
- **The window has its own icon**, so you can pick it out in a dock or a list of windows. See "The icon"
  below for the two small files that takes on some desktops.
- **If the connection drops, the window stays** and gets it back by itself.
- **If the far computer sends no picture** (its screen is asleep, off, or unplugged), the window says so in
  its title and in the terminal, stays dark, and shows the picture when it comes back. A key pressed in the
  window may wake a sleeping screen; Shift is a safe one. kvmdeck presses nothing by itself.
- **Close the KVM's own web page while you use kvmdeck.** On a GL.iNet KVM the two want the video set up
  differently, and each switches it when it starts.
- **How far it is proven:** the tests run the real program, window included, against a stand-in KVM server.
  On a real Comet, sign-in and the window have worked from one Linux desktop (December 2026), and the
  picture has been measured: live H.264 at a steady 60 pictures a second from a 2560x1440 screen. The
  window has been used there to restart a computer into its firmware setup and change a setting, by
  keyboard, with the picture holding at 59 to 60 a second. The keyboard has not been measured there yet
  (no count of keys lost or doubled). Expect rough edges.
- **PiKVM:** the Comet's server is a fork of PiKVM's, and kvmdeck uses the interface PiKVM documents, so
  it should work there too. Nobody has tried it yet.

## Install

On Linux (x86-64, glibc 2.34 or newer: Ubuntu 22.04, Debian 12, Fedora 35 and later), copy and run:

```
mkdir -p ~/.local/bin && curl -fL -o ~/.local/bin/kvmdeck.new https://github.com/code-wheel/kvmdeck/releases/download/v0.1.1-dev/kvmdeck-x86_64-linux && chmod +x ~/.local/bin/kvmdeck.new && mv ~/.local/bin/kvmdeck.new ~/.local/bin/kvmdeck && ~/.local/bin/kvmdeck update && ~/.local/bin/kvmdeck --version
```

That fetches test build 0.1.1-dev and has it update itself, so you end on the newest test build whatever
it is by then. There is no finished release with the window yet: the release page's "latest" is 0.0.1, an
early build that can only type and press keys.

(It fetches the build beside the old one and then swaps the name, so it works even while kvmdeck is
running. A window that is open keeps the old build until you close it and open it again.)

After that, updating is one short command:

```
kvmdeck update
```

It fetches the newest build, checks it against the checksum the release page states, makes sure it runs, and
only then puts it in place. The build that was in place is kept beside it as `kvmdeck.previous`.

Or build it yourself: see Build below.

## Use

```
kvmdeck login HOST          # asks for the KVM's password, once
kvmdeck view HOST           # a window on the far computer: its picture, your keyboard and mouse
kvmdeck view HOST --clipboard you@far-computer   # the same, with a shared clipboard (see below)
kvmdeck view HOST --picture stills   # hold the picture to a plainer way (h264, jpeg or stills) if a better one misbehaves
kvmdeck view HOST --full-title   # say everything in the title bar, not only what is out of the ordinary
kvmdeck look HOST far.jpg   # one picture of the far screen, in its own colours, into a file only you can read
kvmdeck type HOST "hello"   # types on the far computer
kvmdeck key HOST Enter      # taps keys by name
kvmdeck key HOST ControlLeft+AltLeft+Delete   # presses keys together
kvmdeck release HOST        # lets go of every key (for a key stuck down)
kvmdeck report HOST         # looks at how the KVM's picture really behaves, and says it in a few lines
kvmdeck report HOST --type-it   # the same, and types the report on the far computer
kvmdeck check HOST          # is the sign-in still good
kvmdeck keep HOST           # keep the sign-in from running out (run it every hour or so; see below)
kvmdeck share-login HOST you@other-computer   # let another computer of yours use this sign-in (over ssh)
kvmdeck cert HOST           # which certificate the KVM presents
kvmdeck --help
```

`HOST` is the KVM's name or address on your network, like `192.168.1.50`. One sign-in does for all of a
KVM's names: under a name or address you have not used before, kvmdeck knows the KVM by its certificate and
uses the sign-in it has.

- **Signing in:** the user is `admin`, as on the KVM's own web page, and the password is the one you type
  there. If your KVM asks for a 6-digit code, type it right after the password, with no space.
  `--show-password` shows what you type.
- **Your password is never kept.** Sign-in keeps a session token in `~/.config/kvmdeck/`, readable by you only.
- **A Comet's sign-in runs out** 12 hours after it was made, unless it hears in the last 6 that the sign-in is
  in use. Every kvmdeck command that reaches the KVM says so, and an open window says it every 10 minutes. To
  keep a sign-in for days without using it, run `kvmdeck keep HOST` every hour or so from a timer. It presses
  no key, but a Comet lets go of any key held down whenever anything connects, so it can cut short a key held
  at that moment. A restart of the KVM ends every sign-in: then `kvmdeck login HOST` again.
- **The KVM's certificate is remembered at the first sign-in.** If another one shows up later, kvmdeck stops
  before it sends a password or a key.
- **No key is left down.** Stop it part-way with Ctrl+C and it lets go of what it holds first. The window
  does the same when it closes or when another window takes the keyboard.
- **In the window, keys go to the far computer by position,** so the far computer's own layout applies. Keys
  your desktop takes for itself (Alt+Tab, the Super key) do not reach it: send those from a terminal with
  `kvmdeck key HOST AltLeft+Tab` or `kvmdeck key HOST MetaLeft`.
- **The window takes the far screen's own size** when the first picture comes, if the far screen is larger
  than the window and fits on yours. Each dot of the picture is then one of the window's: the sharpest the
  picture can be. Resized, the picture is fitted to the window, less the strip under it, and **Ctrl+Alt+0**
  brings the window back to the far screen's own size. That 0 is the one key the window keeps for itself: the
  Ctrl and Alt before it still reach the far computer, pressed and let go with nothing between.
- **US layout.** A character it cannot type stops the whole text, so nothing goes missing quietly.

## Shared clipboard

Copy on one computer, paste on the other, as with a virtual machine:

```
kvmdeck view HOST --clipboard you@far-computer
```

`far-computer` is the computer the KVM controls, not the KVM. A KVM carries only picture, keys and mouse, so
the clipboard needs a small helper on the far computer, the way a virtual machine needs its guest tools.
kvmdeck starts that helper itself over ssh. For that:

- kvmdeck is installed on the far computer too,
- you can `ssh you@far-computer` from here with no password (ssh keys),
- a desktop session is running there.

That is needed once: the far computer is remembered, and next time plain `kvmdeck view HOST` shares again.

**The box in the window's bottom edge, Share copy and paste,** switches it off and on at any time, and the window
remembers which. Beside the box it says how it is going, and why if it is not working. If the far computer is
asleep or restarts, the box stays ticked and kvmdeck keeps trying until it is back. `--no-clipboard` opens the
window with the box not ticked.

- **Text only,** up to a megabyte at a time. Pictures and files stay where they are.
- **While the box is ticked, whatever you copy on either computer goes to the other,** a password included.
- When sharing starts, what this computer holds goes to the far one, in place of what was on its clipboard.

## The icon

The window carries its icon itself, and on many desktops that is all it takes. Recent GNOME does not look
at a window's own icon: it shows the icon of the program a window belongs to, which it finds in a "desktop
entry". So `kvmdeck view` keeps two small files in your own data folder (`$XDG_DATA_HOME`, or
`~/.local/share`), and says so in the terminal the one time it writes them:

```
~/.local/share/applications/kvmdeck.desktop
~/.local/share/icons/hicolor/256x256/apps/kvmdeck.png
```

The entry starts nothing and is hidden from the list of programs: kvmdeck is still run from a terminal.
The very first window may show a plain icon at first: GNOME reads a new entry about five seconds after it
is written. If the icon has not appeared a little after that, close the window and open it again. Delete
the two files if you do not want them; the next `kvmdeck view` writes them again.

The drawing is this project's own: `assets/icon.svg`, made by `assets/make-icon.py`.

It carries text only, any text. While the window is open, text you copy on either computer goes to the
other one, passwords included. It travels inside ssh.

## Build

```
cargo build --release
```

Needs Rust and nothing else: no system libraries.

## Test

```
cargo test                   # unit tests, and end-to-end tests against a stand-in KVM on this machine
bash e2e/view-test.sh        # tests the window on a private, hidden screen (needs xvfb, xdotool, python3-pil)
bash e2e/judge-test.sh       # tests the judge (needs an X11 desktop; covers the screen for a minute)
bash e2e/live.sh HOST        # the live suite, run on the computer the KVM controls, after a sign-in
```

`e2e/judge.sh` runs on the computer the KVM controls and says what really arrived there, character by
character, and which keys were never let go. It works for anything that types through the KVM, a web page
and a person included. If your KVM's web page drops or repeats keys, it can show you which ones.

`e2e/one-command.sh HOST 'COMMAND'` types one command into a terminal on the far computer, for when nothing
but the KVM reaches it. It watches the far screen on a hidden screen of its own and asks before each step:
is this the desktop, unlocked, with nobody at it; did a terminal come up at an empty prompt; is the command
done. It stops at anything it did not expect, then closes the terminal and checks the far screen is as it
was found. It types on someone's computer, so run it only when that computer's owner has said yes.

## Builds and releases

Every pull request, and every commit on `main`, is checked on GitHub (`.github/workflows/ci.yml`): formatting,
lint, `cargo test`, the window's tests on a hidden screen, and the Linux build itself, which is kept with the
run so a pull request's build can be fetched and tried.

A version tag (`v0.1.1-dev`) builds that version on GitHub and puts it on the release page
(`.github/workflows/publish.yml`), where `kvmdeck update` finds it. Nobody uploads a build by hand.
`release.json` holds the checks run before the tag is pushed and after the build is out. A version with a
dash in it is a test build: copies of a test build follow it, and copies of a released build do not.

## License

Apache-2.0. See [LICENSE](LICENSE).
