//! kvmdeck: a native client for PiKVM-style remote KVMs. It signs in, sends keys, and opens a window on the far computer.

mod conn;
mod desktop;
mod input;
mod keys;
mod look;
mod picture;
mod probe;
mod report;
mod resize;
mod share;
mod strip;
mod update;
mod view;

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const USAGE: &str = "kvmdeck: reach a computer through a PiKVM-style KVM, with no browser

  kvmdeck login HOST [USER]     sign in (asks for the password; keeps a session token, never the password)
  kvmdeck cert HOST             show the certificate the KVM presents, and whether it is the remembered one
  kvmdeck check HOST            is the sign-in still good
  kvmdeck keep HOST             keep the sign-in from running out: say it is in use, and wait for the KVM's
                                answer. A Comet ends a sign-in 12 hours after it was made unless it hears this
                                in the last 6, so run it every hour or so (from a timer) to keep one for days.
                                Sends no key, but a Comet lets go of any key held down when anything connects.
  kvmdeck share-login HOST YOU@OTHER   let another computer of yours use this sign-in (copied there over ssh;
                                no password needed)
  kvmdeck view HOST             open a window on the far computer: its picture, your keyboard and mouse
      --clipboard YOU@FAR       share the clipboard with the far computer, like a virtual machine does: copy on
                                one, paste on the other. FAR is the far computer itself (not the KVM), reached by
                                ssh with no password, with kvmdeck installed there too. Remembered for next time.
      --no-clipboard            switch that off. The box in the window's bottom edge, Share copy and paste, does
                                the same at any time, and on again. It is remembered too.
      --picture WAY             get the picture this way and no better: h264 (the default: best first), jpeg,
                                or stills. For when a better way misbehaves on your KVM.
      --full-title              say everything in the title bar: the picture's size, how it comes, megabits a
                                second, where the keyboard goes. Without it the title is the KVM's name and
                                the pictures a second, plus whatever is not as it should be.
  kvmdeck report HOST           look at how the KVM's picture really behaves, and say it in a few lines
      --type-it                 also type the report on the far computer (into whatever has the keyboard
                                there), for when nothing can be copied across
  kvmdeck look HOST FILE        write one picture of the far screen to FILE (a JPEG, readable by you only), in
                                its own colours. Presses nothing. It watches the way a viewer does, so a Comet lets
                                go of any key held down, as when anything connects; and one showing its own video
                                for its web page is switched to its standard video for the look and back (a page
                                open on it loses its picture for those few seconds).
  kvmdeck type HOST TEXT        type TEXT on the far computer, key by key (TEXT of - reads it from standard input)
  kvmdeck key HOST KEY...       tap keys by name, one after another (KeyA, Enter, F2 ...); join names with +
                                to press them together (ControlLeft+AltLeft+Delete, AltLeft+Tab, MetaLeft)
  kvmdeck release HOST          let go of every key on the far computer (for a key that is stuck down)

  kvmdeck update                fetch the newest build and put it in place of this one (checked against the
                                release page's checksum; the build in place is kept as kvmdeck.previous)

  HOST is the KVM's name or address. One sign-in does for all of a KVM's names: under a name not used
  before, kvmdeck knows the KVM by its certificate and uses the sign-in it has.

  --hold MS           how long each key stays down (default 40)
  --gap MS            the pause after each key comes up (default 20)
  --show-password     with login: show the password as you type it
  --password-stdin    with login: read the password from standard input, for scripts
  --version           print the version

Stopping it part-way (Ctrl+C) lets go of every key it was holding before it exits.";

/// Set by Ctrl+C or a request to end: finish cleanly, leaving no key down.
pub(crate) static STOP: AtomicBool = AtomicBool::new(false);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version") {
        // Release builds are made with KVMDECK_COMMIT set, so a build can say exactly what it is.
        println!("kvmdeck {}{}", env!("CARGO_PKG_VERSION"), option_env!("KVMDECK_COMMIT").map(|c| format!(" ({c})")).unwrap_or_default());
        return;
    }
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h" || a == "help") {
        println!("{USAGE}");
        return;
    }
    ctrlc::set_handler(|| STOP.store(true, Ordering::SeqCst)).ok();
    match run(args) {
        Ok(()) if STOP.load(Ordering::SeqCst) => std::process::exit(130),
        Ok(()) => {}
        Err(message) => {
            eprintln!("kvmdeck: {message}");
            std::process::exit(1);
        }
    }
}

/// Take `--name VALUE` out of the arguments, as milliseconds.
fn take_ms(args: &mut Vec<String>, name: &str, default: u64) -> Result<Duration, String> {
    let Some(at) = args.iter().position(|a| a == name) else { return Ok(Duration::from_millis(default)) };
    let value = args.get(at + 1).and_then(|v| v.parse::<u64>().ok()).ok_or(format!("{name} needs a number of milliseconds"))?;
    args.drain(at..=at + 1);
    Ok(Duration::from_millis(value))
}

/// Take `--name VALUE` out of the arguments.
fn take_value(args: &mut Vec<String>, name: &str) -> Result<Option<String>, String> {
    let Some(at) = args.iter().position(|a| a == name) else { return Ok(None) };
    let value = args.get(at + 1).filter(|v| !v.starts_with("--")).cloned().ok_or(format!("{name} needs a value after it"))?;
    args.drain(at..=at + 1);
    Ok(Some(value))
}

/// Take a plain `--name` switch out of the arguments.
fn take_switch(args: &mut Vec<String>, name: &str) -> bool {
    let before = args.len();
    args.retain(|a| a != name);
    args.len() != before
}

fn run(mut args: Vec<String>) -> Result<(), String> {
    let hold = take_ms(&mut args, "--hold", 40)?;
    let gap = take_ms(&mut args, "--gap", 20)?;
    let password_stdin = take_switch(&mut args, "--password-stdin");
    let clipboard = take_value(&mut args, "--clipboard")?;
    let clipboard_command = take_value(&mut args, "--clipboard-command")?;
    let no_clipboard = take_switch(&mut args, "--no-clipboard");
    let type_it = take_switch(&mut args, "--type-it");
    let skip_ways = match take_value(&mut args, "--picture")?.as_deref() {
        None | Some("h264") => 0,
        Some("jpeg") => 1,
        Some("stills") => 2,
        Some(other) => return Err(format!("--picture takes h264, jpeg or stills, not {other:?}")),
    };
    let show_password = take_switch(&mut args, "--show-password");
    let full_title = take_switch(&mut args, "--full-title");
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    // The text to type may itself start with "--", so only the words before it are checked for stray options.
    let checked = if words.first() == Some(&"type") { &words[..words.len().min(2)] } else { &words[..] };
    if let Some(unknown) = checked.iter().find(|a| a.starts_with("--")) {
        return Err(format!("{unknown} is not an option kvmdeck knows. See: kvmdeck --help"));
    }
    match words.as_slice() {
        ["login", host] => login(host, "admin", password_stdin, show_password),
        ["login", host, user] => login(host, user, password_stdin, show_password),
        ["cert", host] => {
            let kvm = conn::Kvm::open(host)?;
            let seen = kvm.present_certificate()?;
            println!("{host} presents the certificate with fingerprint {seen}");
            println!(
                "{}",
                if kvm.knows_certificate() { "it is the one remembered" } else { "none is remembered yet for this KVM (the first sign-in remembers it)" }
            );
            Ok(())
        }
        ["check", host] => {
            let good = conn::Kvm::open(host)?.check()?;
            println!("{}", if good { "signed in" } else { "not signed in: the token is no longer good" });
            if good {
                Ok(())
            } else {
                Err(format!("run: kvmdeck login {host}"))
            }
        }
        ["keep", host] => {
            let kvm = conn::Kvm::open(host)?;
            if !kvm.knows_certificate() {
                return Err(kvm.not_known());
            }
            let version = kvm.keep_signed_in()?;
            println!("signed in to {host}, and the KVM heard that the sign-in is in use (server {version})");
            Ok(())
        }
        ["look", host, file] => look::run(host, file),
        ["type", host, "-"] => {
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text).map_err(|e| format!("cannot read the text: {e}"))?;
            // One final line end is how a shell ends its output, not an Enter the writer meant.
            let text = text.strip_suffix('\n').unwrap_or(&text);
            send(host, &keys::steps_for(text)?, hold, gap)
        }
        ["type", host, text] => send(host, &keys::steps_for(text)?, hold, gap),
        ["view", host] => {
            // How to start the clipboard helper: given now (and remembered), or remembered from before.
            let kvm = conn::Kvm::open(host)?;
            let command = clipboard.as_deref().map(share::over_ssh).transpose()?.or(clipboard_command);
            if let Some(command) = &command {
                kvm.set_clipboard(command)?;
            }
            if no_clipboard || command.is_some() {
                kvm.share_clipboard(!no_clipboard)?;
            }
            view::run(kvm, skip_ways, full_title)
        }
        ["update"] => update::run(),
        ["report", host] => report::run(host, type_it, &STOP),
        ["share-login", host, target] => {
            conn::Kvm::open(host)?.share_login(target)?;
            println!("{target} can now use this sign-in to {host}");
            Ok(())
        }
        // The helper the window starts on the far computer for the shared clipboard. Not run by hand.
        ["clip-agent"] => share::agent(),
        ["release", host] => send(host, &keys::release_all(), hold, Duration::from_millis(2)),
        ["key", host, names @ ..] if !names.is_empty() => {
            let mut steps = Vec::new();
            for name in names {
                steps.extend(keys::chord(name)?);
            }
            send(host, &steps, hold, gap)
        }
        _ => Err("that is not a command kvmdeck knows. See: kvmdeck --help".into()),
    }
}

fn login(host: &str, user: &str, password_stdin: bool, show_password: bool) -> Result<(), String> {
    let kvm = conn::Kvm::open(host)?;
    if show_password && !password_stdin {
        eprint!("password for {user} on {host} (it shows as you type): ");
    }
    let password = if password_stdin || show_password {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).map_err(|e| format!("cannot read the password: {e}"))?;
        line.trim_end_matches(['\n', '\r']).to_string()
    } else {
        rpassword::prompt_password(format!("password for {user} on {host}: ")).map_err(|e| format!("cannot read the password: {e}"))?
    };
    if password.is_empty() {
        return Err("no password given".into());
    }
    let first = !kvm.knows_certificate();
    kvm.login(user, &password)?;
    if first {
        kvm.remember_certificate()?;
        println!("first sign-in to {host}: remembered its certificate, fingerprint {}", kvm.seen_certificate().unwrap_or_default());
    }
    println!("signed in to {host} as {user}");
    Ok(())
}

fn send(host: &str, steps: &[keys::Step], hold: Duration, gap: Duration) -> Result<(), String> {
    let kvm = conn::Kvm::open(host)?;
    if !kvm.knows_certificate() {
        return Err(kvm.not_known());
    }
    let (mut channel, version) = kvm.channel(false)?;
    let sent = conn::send_steps(&mut channel, steps, hold, gap, &STOP)?;
    channel.close(None).ok();
    channel.flush().ok();
    let presses = steps[..sent].iter().filter(|s| s.1).count();
    if sent < steps.len() {
        println!("stopped: sent {presses} key presses to {host} and let go of every key (server {version})");
    } else {
        println!("sent {presses} key presses and {} releases to {host} (server {version})", sent - presses);
    }
    Ok(())
}
