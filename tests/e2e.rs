//! End to end with no device: the real kvmdeck program against a stand-in KVM server on this machine,
//! over real TLS, HTTP and WebSocket. The stand-in answers the way the Comet's open server code does
//! (sign-in, the check, the live channel), and writes down everything the client sends it.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::*;

#[test]
fn the_first_sign_in_remembers_the_certificate_and_keeps_the_token_but_never_the_password() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    let (code, said) = kvmdeck(&dir, &["login", &fake.host(), "--password-stdin"], Some(&format!("{PASSWORD}\n")));
    assert_eq!(code, 0, "{said}");
    assert!(said.contains(&fake.fingerprint), "the fingerprint shown is not the server's own: {said}");
    assert_eq!(fake.seen.lock().unwrap().logins, vec![("admin".to_string(), PASSWORD.to_string())]);

    let folder = dir.join("kvmdeck");
    assert_eq!(std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::read_to_string(folder.join(format!("{}.cert", fake.host()))).unwrap(), fake.fingerprint);
    let token = folder.join(format!("{}.token", fake.host()));
    assert_eq!(std::fs::read_to_string(&token).unwrap(), TOKEN);
    assert_eq!(std::fs::metadata(&token).unwrap().permissions().mode() & 0o777, 0o600);
    for file in std::fs::read_dir(&folder).unwrap() {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        assert!(!text.contains(PASSWORD) && !text.contains("correct"), "the password was written to disk");
    }
    assert!(!said.contains(PASSWORD) && !said.contains(TOKEN), "a secret was printed: {said}");

    let (code, said) = kvmdeck(&dir, &["check", &fake.host()], None);
    assert_eq!((code, said.trim()), (0, "signed in"));
}

#[test]
fn typing_sends_each_key_down_then_up_in_order_and_holds_it() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["type", &fake.host(), "aB1", "--hold", "60", "--gap", "30"], None);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("sent 4 key presses and 4 releases") && said.contains("server 4.16"), "{said}");
    assert_eq!(
        fake.events(),
        pairs(&[
            ("KeyA", true),
            ("KeyA", false),
            ("ShiftLeft", true),
            ("KeyB", true),
            ("KeyB", false),
            ("ShiftLeft", false),
            ("Digit1", true),
            ("Digit1", false)
        ])
    );
    let seen = fake.seen.lock().unwrap();
    let held = seen.events[1].0 - seen.events[0].0;
    assert!(held >= Duration::from_millis(50) && held < Duration::from_millis(400), "KeyA was down for {held:?}, asked for 60 ms");
    let gap = seen.events[2].0 - seen.events[1].0;
    assert!(gap >= Duration::from_millis(22), "only {gap:?} before the next key, asked for 30 ms");
}

#[test]
fn the_session_stays_open_a_moment_after_the_last_key() {
    // The real server throws away key events still waiting when a session closes.
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    assert_eq!(kvmdeck(&dir, &["type", &fake.host(), "a", "--gap", "0"], None).0, 0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while fake.seen.lock().unwrap().session_closed_at.is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let seen = fake.seen.lock().unwrap();
    let waited = seen.session_closed_at.expect("the session never closed") - seen.events.last().unwrap().0;
    assert!(waited >= Duration::from_millis(120), "the session closed {waited:?} after the last key");
}

#[test]
fn a_wrong_password_keeps_nothing() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    let (code, said) = kvmdeck(&dir, &["login", &fake.host(), "--password-stdin"], Some("not the password\n"));
    assert_eq!(code, 1);
    assert!(said.contains("refused that password for the user \"admin\"") && said.contains("own web page") && said.contains("--show-password"), "{said}");
    assert_eq!(std::fs::read_dir(dir.join("kvmdeck")).unwrap().count(), 0, "something was kept after a refused sign-in");
    let (code, said) = kvmdeck(&dir, &["type", &fake.host(), "a"], None);
    assert_eq!(code, 1, "{said}");
    assert!(fake.events().is_empty());
}

#[test]
fn nothing_is_sent_to_a_kvm_never_signed_in_to() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    for args in
        [vec!["type", "HOST", "a"], vec!["key", "HOST", "Enter"], vec!["release", "HOST"], vec!["keep", "HOST"], vec!["look", "HOST", "/nonexistent/look.jpg"]]
    {
        let args: Vec<String> = args.iter().map(|a| a.replace("HOST", &fake.host())).collect();
        let (code, said) = kvmdeck(&dir, &args.iter().map(String::as_str).collect::<Vec<_>>(), None);
        assert_eq!(code, 1, "{said}");
        assert!(said.contains("is not known yet"), "{said}");
    }
    assert_eq!(fake.seen.lock().unwrap().connections, 0, "it connected before any sign-in");
}

#[test]
fn a_token_that_went_bad_sends_nothing_and_says_to_sign_in_again() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    fake.token_good.store(false, Ordering::SeqCst);
    let (code, said) = kvmdeck(&dir, &["type", &fake.host(), "a"], None);
    assert_eq!(code, 1);
    assert!(said.contains("sign-in has run out") && said.contains("kvmdeck login"), "{said}");
    assert!(fake.events().is_empty());
    let (code, said) = kvmdeck(&dir, &["check", &fake.host()], None);
    assert_eq!(code, 1);
    assert!(said.contains("not signed in"), "{said}");
}

/// Sign in to a stand-in whose sign-ins last `lasts`, the way a Comet's do. Returns when the sign-in was done.
fn sign_in_lasting(fake: &Fake, dir: &std::path::Path, lasts: Duration) -> Instant {
    *fake.sign_in_lasts.lock().unwrap() = Some(lasts);
    sign_in(fake, dir);
    Instant::now()
}

fn sleep_until(when: Instant) {
    std::thread::sleep(when.saturating_duration_since(Instant::now()));
}

fn signed_in(fake: &Fake, dir: &std::path::Path) -> bool {
    let (code, said) = kvmdeck(dir, &["check", &fake.host()], None);
    assert_eq!(code == 0, said.lines().next() == Some("signed in"), "{said}");
    code == 0
}

// A Comet ends a sign-in 12 hours after it was made, and starts the 12 hours again only when it hears "still
// here" with less than 6 left. Here the same with 4 seconds.
#[test]
fn keep_stops_a_sign_in_from_running_out_and_says_so_when_it_has() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    let lasts = Duration::from_secs(4);
    let signed_at = sign_in_lasting(&fake, &dir, lasts);

    sleep_until(signed_at + Duration::from_millis(2500));
    let (code, said) = kvmdeck(&dir, &["keep", &fake.host()], None);
    let kept_at = Instant::now();
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("signed in to") && said.contains("in use"), "{said}");
    assert!(fake.events().is_empty() && fake.seen.lock().unwrap().all.is_empty(), "keep must send no key and no other event");

    // Past the time the sign-in was made to last, it is still good: keep renewed it.
    sleep_until(signed_at + lasts + Duration::from_millis(500));
    assert!(signed_in(&fake, &dir), "the sign-in ran out though keep was run in time");

    // A check does not renew it: left alone, it runs out, and keep says how to get it back.
    sleep_until(kept_at + lasts + Duration::from_millis(500));
    assert!(!signed_in(&fake, &dir), "the sign-in should have run out");
    let (code, said) = kvmdeck(&dir, &["keep", &fake.host()], None);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("sign-in has run out") && said.contains(&format!("kvmdeck login {}", fake.host())), "{said}");
}

#[test]
fn every_use_of_the_kvm_tells_it_the_sign_in_is_in_use() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    let lasts = Duration::from_secs(4);
    let signed_at = sign_in_lasting(&fake, &dir, lasts);
    sleep_until(signed_at + Duration::from_millis(2500));
    let (code, said) = kvmdeck(&dir, &["key", &fake.host(), "Enter"], None);
    assert_eq!(code, 0, "{said}");
    assert_eq!(fake.events(), pairs(&[("Enter", true), ("Enter", false)]));
    assert_eq!(fake.seen.lock().unwrap().still_here, 1, "it should say once that the sign-in is in use");
    sleep_until(signed_at + lasts + Duration::from_millis(500));
    assert!(signed_in(&fake, &dir), "the sign-in ran out though the KVM was used in time");
}

/// The dots of a JPEG, as any JPEG reader gives them.
fn dots(jpeg: &[u8]) -> Vec<u8> {
    zune_jpeg::JpegDecoder::new(jpeg).decode().unwrap()
}

/// How far apart two pictures are, on average, in shades of 255.
fn apart(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len(), "pictures of different sizes");
    a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).abs()).sum::<f64>() / a.len() as f64
}

#[test]
fn look_writes_the_far_screen_in_its_own_colours_for_you_only_and_presses_nothing() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let file = dir.join("far.jpg");
    std::fs::write(&file, "an older look").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    // As a Comet starts out: showing its own video for its web page, which has no stills to give.
    let (code, said) = kvmdeck(&dir, &["look", &fake.host(), file.to_str().unwrap()], None);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains(&format!("{}x{}", PICTURE_SIZE.0, PICTURE_SIZE.1)), "it should say the picture's size: {said}");
    assert!(said.contains("switched to its standard video for this look, and back"), "it should say it switched: {said}");
    let (written, as_sent, screen) = (dots(&std::fs::read(&file).unwrap()), dots(&picture()), screen_rgb(false));
    assert!(apart(&as_sent, &screen) > 8.0, "the KVM's still should be pale, as a Comet's is, or this proves nothing");
    assert!(apart(&written, &screen) < 3.0, "the file should show the far screen's own colours, not the KVM's pale ones");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600, "it shows someone's screen: for its owner only");
    let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).filter(|n| n.to_string_lossy().starts_with("far.jpg.")).collect();
    assert!(leftovers.is_empty(), "nothing half-written may be left beside it: {leftovers:?}");
    {
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen.pictures_served, 1);
        assert!(seen.all.is_empty() && seen.events.is_empty(), "a look presses nothing");
        assert_eq!(seen.sessions_opened, 1, "it watches as a viewer does: one live channel, asking for the picture");
        assert_eq!(seen.params_set, ["gl_webrtc=false", "gl_webrtc=true"], "switched for the look and back, and nothing else changed");
    }
    assert!(fake.own_pipeline.load(Ordering::SeqCst), "the KVM should be left showing its own video, as it was");

    // Showing its standard video already (a window open on it, say): nothing to switch, nothing switched.
    fake.own_pipeline.store(false, Ordering::SeqCst);
    fake.seen.lock().unwrap().params_set.clear();
    let (code, said) = kvmdeck(&dir, &["look", &fake.host(), file.to_str().unwrap()], None);
    assert_eq!(code, 0, "{said}");
    assert!(!said.contains("switched"), "{said}");
    assert!(fake.seen.lock().unwrap().params_set.is_empty(), "nothing should be switched when nothing needs it");
    assert!(apart(&dots(&std::fs::read(&file).unwrap()), &screen) < 3.0);
}

#[test]
fn look_says_plainly_when_there_is_no_picture_or_no_sign_in_and_writes_nothing() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let file = dir.join("far.jpg");
    fake.signal.store(false, Ordering::SeqCst);
    // Showing its own video (as a Comet starts out) and showing its standard video: both say nothing comes in.
    for own_video in [true, false] {
        fake.own_pipeline.store(own_video, Ordering::SeqCst);
        let (code, said) = kvmdeck(&dir, &["look", &fake.host(), file.to_str().unwrap()], None);
        assert_eq!(code, 1, "{said}");
        assert!(said.contains("the far computer sends no picture: its screen is asleep, off, or unplugged"), "{said}");
        assert!(said.contains(&format!("kvmdeck key {} ShiftLeft", fake.host())), "it should say how to wake the screen: {said}");
        assert!(!file.exists(), "no picture, no file");
        let seen = fake.seen.lock().unwrap();
        assert!(seen.events.is_empty(), "it says how to wake the screen, and leaves that to you");
        assert!(seen.params_set.is_empty(), "nothing should be switched just to find that no picture comes in");
    }

    fake.signal.store(true, Ordering::SeqCst);
    fake.token_good.store(false, Ordering::SeqCst);
    let (code, said) = kvmdeck(&dir, &["look", &fake.host(), file.to_str().unwrap()], None);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("sign-in has run out") && said.contains("kvmdeck login"), "{said}");
    assert!(!file.exists());
}

#[test]
fn a_changed_certificate_is_refused_before_anything_is_sent_even_the_password() {
    let (mut fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let remembered = fake.fingerprint.clone();
    // Something else now answers at the same address, with another certificate.
    fake.become_an_impostor();
    assert_ne!(fake.fingerprint, remembered);
    for (args, stdin) in
        [(vec!["type", "HOST", "a"], None), (vec!["check", "HOST"], None), (vec!["login", "HOST", "--password-stdin"], Some(format!("{PASSWORD}\n")))]
    {
        let args: Vec<String> = args.iter().map(|a| a.replace("HOST", &fake.host())).collect();
        let (code, said) = kvmdeck(&dir, &args.iter().map(String::as_str).collect::<Vec<_>>(), stdin.as_deref());
        assert_eq!(code, 1, "{said}");
        assert!(said.contains("not the one remembered"), "{said}");
    }
    let seen = fake.seen.lock().unwrap();
    assert!(seen.connections >= 3, "it should have tried to connect each time");
    assert!(seen.logins.is_empty(), "the password was sent to a server with the wrong certificate");
    assert!(seen.events.is_empty());
}

#[test]
fn a_second_sign_in_step_and_too_many_tries_are_said_plainly() {
    for (mode, words) in [(Mode::TwoStep, "second sign-in step"), (Mode::TooManyTries, "too many tries")] {
        let (fake, dir) = (Fake::start(mode), settings());
        let (code, said) = kvmdeck(&dir, &["login", &fake.host(), "--password-stdin"], Some(&format!("{PASSWORD}\n")));
        assert_eq!(code, 1);
        assert!(said.contains(words), "{said}");
        assert_eq!(std::fs::read_dir(dir.join("kvmdeck")).unwrap().count(), 0);
    }
}

#[test]
fn release_lets_go_of_every_key_and_presses_none() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["release", &fake.host()], None);
    assert_eq!(code, 0, "{said}");
    let events = fake.events();
    assert_eq!(events.len(), 111);
    assert!(events.iter().all(|(_, state)| !state), "release pressed a key");
    assert!(events.contains(&("KeyW".to_string(), false)) && events.contains(&("ControlLeft".to_string(), false)));
}

#[test]
fn text_from_standard_input_is_typed_without_its_final_line_end() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["type", &fake.host(), "-"], Some("hi\n"));
    assert_eq!(code, 0, "{said}");
    assert_eq!(fake.events(), pairs(&[("KeyH", true), ("KeyH", false), ("KeyI", true), ("KeyI", false)]));
}

#[test]
fn a_character_it_cannot_type_stops_before_anything_is_sent() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["type", &fake.host(), "abc é"], None);
    assert_eq!(code, 1);
    assert!(said.contains("cannot type the character"), "{said}");
    assert!(fake.events().is_empty(), "part of the text was typed");
}

#[test]
fn stopping_part_way_lets_go_of_the_key_it_was_holding() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let child = Command::new(env!("CARGO_BIN_EXE_kvmdeck"))
        .args(["type", &fake.host(), "ab", "--hold", "8000"])
        .env("XDG_CONFIG_HOME", &dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while fake.events().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fake.events(), pairs(&[("KeyA", true)]), "KeyA should be down and held");
    assert!(Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap().success());
    let stopped = Instant::now();
    let out = child.wait_with_output().unwrap();
    assert!(stopped.elapsed() < Duration::from_secs(3), "it took {:?} to stop", stopped.elapsed());
    assert_eq!(out.status.code(), Some(130));
    assert!(String::from_utf8_lossy(&out.stdout).contains("let go of every key"), "{}", String::from_utf8_lossy(&out.stdout));
    assert_eq!(fake.events(), pairs(&[("KeyA", true), ("KeyA", false)]), "KeyA must be released and KeyB never pressed");
}

#[test]
fn the_password_can_be_shown_as_it_is_typed() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    let (code, said) = kvmdeck(&dir, &["login", &fake.host(), "--show-password"], Some(&format!("{PASSWORD}\n")));
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("it shows as you type"), "the prompt should warn that the password will show: {said}");
    assert_eq!(fake.seen.lock().unwrap().logins, vec![("admin".to_string(), PASSWORD.to_string())]);
}

#[test]
fn a_six_digit_code_typed_after_the_password_goes_along_with_it() {
    // KVMs of this family that ask for a code want it stuck to the end of the password.
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    let (code, _) = kvmdeck(&dir, &["login", &fake.host(), "--password-stdin"], Some(&format!("{PASSWORD}123456\n")));
    assert_eq!(code, 1, "the stand-in has no code switched on, so this must be refused");
    assert_eq!(fake.seen.lock().unwrap().logins, vec![("admin".to_string(), format!("{PASSWORD}123456"))], "the code must reach the KVM unchanged");
}

#[test]
fn keys_joined_with_plus_are_pressed_together() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["key", &fake.host(), "ControlLeft+AltLeft+Delete", "Enter"], None);
    assert_eq!(code, 0, "{said}");
    assert_eq!(
        fake.events(),
        pairs(&[
            ("ControlLeft", true),
            ("AltLeft", true),
            ("Delete", true),
            ("Delete", false),
            ("AltLeft", false),
            ("ControlLeft", false),
            ("Enter", true),
            ("Enter", false)
        ])
    );
    let (code, said) = kvmdeck(&dir, &["key", &fake.host(), "ControlLeft+Nope"], None);
    assert_eq!(code, 1);
    assert!(said.contains("\"Nope\""), "{said}");
    assert_eq!(fake.events().len(), 8, "a wrong name must stop it before anything is sent");
}

#[test]
fn a_clipboard_address_that_is_not_a_plain_ssh_address_is_refused() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["view", &fake.host(), "--clipboard", "me@far; touch /tmp/x"], None);
    assert_eq!(code, 1);
    assert!(said.contains("does not look like an ssh address"), "{said}");
    assert!(!dir.join("kvmdeck").join(format!("{}.clipboard", fake.host())).exists(), "a refused address must not be remembered");
}

#[test]
fn a_picture_way_that_does_not_exist_is_refused() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["view", &fake.host(), "--picture", "hologram"], None);
    assert_eq!(code, 1);
    assert!(said.contains("--picture takes h264, jpeg or stills"), "{said}");
}

#[test]
fn the_report_says_what_the_kvms_picture_really_does() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["report", &fake.host()], None);
    assert_eq!(code, 0, "{said}");
    println!("{said}"); // shown with --nocapture: what a report looks like
    for words in [
        "KVM server 4.16",
        "own pipeline off: 200",
        "ask for H.264: 200",
        "video program up after",
        "\"video_format\":0",
        "H.264 route: ",
        "kind: H.264 profile ",
        " with its header",
        "first bytes: 00 00 ",
        "JPEG route: ",
        "stills: 3 of 3 in ",
    ] {
        assert!(said.contains(words), "the report should hold {words:?}:\n{said}");
    }
    let decoded: u32 = said.split("built-in decoder: ").nth(1).and_then(|rest| rest.split(' ').next()).and_then(|n| n.parse().ok()).unwrap_or(0);
    assert!(decoded > 20, "the built-in decoder should have read the stand-in's video:\n{said}");
    assert!(fake.events().is_empty(), "a plain report must not type anything");
    assert_eq!(fake.seen.lock().unwrap().dropped_for_silence, 0, "the report must keep answering the server while it is busy");
    assert!(!said.contains("closed the live channel"), "{said}");
    assert!(!said.contains("sends no picture"), "the far computer does send a picture here:\n{said}");
}

#[test]
fn video_marked_as_a_comets_is_read_frame_after_frame() {
    // A real Comet's video is High profile and numbers its pictures in twos; the stand-in's own (like a
    // PiKVM's) is Baseline. For anything but Baseline the decoder holds one picture back, and with that
    // numbering it never lets it go by itself. Taking it out after every frame used up one of the decoder's
    // few picture slots each time. On the Comet that was four pictures after each key frame and then "out of
    // memory" until the next: in the window, two pictures a second and an error flickering in the title.
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    fake.comet_video.store(true, std::sync::atomic::Ordering::SeqCst);
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["report", &fake.host()], None);
    assert_eq!(code, 0, "{said}");
    let route = said.lines().find(|line| line.starts_with("H.264 route: ")).unwrap_or_else(|| panic!("no H.264 line:\n{said}"));
    println!("{route}"); // shown with --nocapture
    assert!(route.contains("kind: H.264 profile 77 "), "the stand-in should be sending Main profile here: {route}");
    assert!(!route.contains(", decoder: "), "the decoder should have nothing to complain of: {route}");
    let number = |before: &str| -> u32 { route.split(before).nth(1).and_then(|rest| rest.split(' ').next()).and_then(|n| n.parse().ok()).unwrap_or(0) };
    let (frames, pictures) = (number("H.264 route: "), number("built-in decoder: "));
    // One picture is still in the decoder at the end: it comes out when the next frame goes in.
    assert!(frames > 20 && pictures + 1 >= frames, "every frame but the last should have become a picture, {pictures} of {frames} did: {route}");
}

#[test]
fn the_report_says_in_plain_words_when_the_far_computer_sends_no_picture() {
    // What a real Comet gave with the far screen asleep: every route up, and nothing on any of them.
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    fake.signal.store(false, Ordering::SeqCst);
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["report", &fake.host()], None);
    assert_eq!(code, 0, "{said}");
    println!("{said}"); // shown with --nocapture
    let plainly = format!(
        "the far computer sends no picture: its screen is asleep, off, or unplugged. If it is asleep, this may wake it: kvmdeck key {} ShiftLeft",
        fake.host()
    );
    for words in [
        "video program up after",
        "\"real_resolution\":\"no_signal\"",
        "H.264 route: 0 frames",
        "JPEG route: the KVM answered 502",
        "stills: 0 of 3",
        plainly.as_str(),
    ] {
        assert!(said.contains(words), "the report should hold {words:?}:\n{said}");
    }
    assert!(said.find(&plainly) > said.find("stills: "), "the plain reason comes last, after the numbers it explains:\n{said}");
    assert!(fake.seen.lock().unwrap().all.is_empty(), "a report must not press a key or move the mouse, to find out or to wake the far computer");
}

/// The names of what is kept in a settings folder.
fn kept(settings: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(settings.join("kvmdeck")).unwrap().map(|file| file.unwrap().file_name().to_string_lossy().to_string()).collect();
    names.sort();
    names
}

#[test]
fn a_kvm_signed_in_to_under_one_name_is_found_under_another_by_its_certificate() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir); // by its address
    let name = format!("localhost:{}", fake.port); // the same KVM, by a name
    let (code, said) = kvmdeck(&dir, &["key", &name, "Enter"], None);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains(&format!("{name} is the KVM you signed in to as {}", fake.host())), "it should say whose sign-in it is using: {said}");
    assert_eq!(fake.events(), pairs(&[("Enter", true), ("Enter", false)]));
    let (code, said) = kvmdeck(&dir, &["check", &name], None);
    assert!(code == 0 && said.lines().next() == Some("signed in"), "{said}");

    // Signing in under the second name renews the one sign-in. It does not start another.
    let (code, said) = kvmdeck(&dir, &["login", &name, "--password-stdin"], Some(&format!("{PASSWORD}\n")));
    assert_eq!(code, 0, "{said}");
    assert!(!said.contains("first sign-in"), "it is not a first sign-in to this KVM: {said}");
    assert_eq!(kept(&dir), vec![format!("{}.cert", fake.host()), format!("{}.token", fake.host())], "one KVM, one sign-in");

    // When that sign-in runs out, the way back is given with the name that was typed.
    fake.token_good.store(false, Ordering::SeqCst);
    let (code, said) = kvmdeck(&dir, &["key", &name, "Enter"], None);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("sign-in has run out") && said.contains(&format!("kvmdeck login {name}")), "{said}");
    assert_eq!(fake.events().len(), 2, "nothing more was typed");
}

#[test]
fn another_kvm_is_not_taken_for_the_one_signed_in_to_and_is_never_shown_the_token() {
    let (mut known, stranger, dir) = (Fake::start(Mode::Normal), Fake::start(Mode::Normal), settings());
    sign_in(&known, &dir);
    let before = kept(&dir);
    for args in [vec!["type", "HOST", "a"], vec!["key", "HOST", "Enter"], vec!["release", "HOST"], vec!["check", "HOST"], vec!["report", "HOST"]] {
        let args: Vec<String> = args.iter().map(|a| a.replace("HOST", &stranger.host())).collect();
        let (code, said) = kvmdeck(&dir, &args.iter().map(String::as_str).collect::<Vec<_>>(), None);
        assert_eq!(code, 1, "{said}");
        assert!(said.contains(&format!("kvmdeck login {}", stranger.host())), "{said}");
        assert!(
            said.contains(&format!(
                "You have a sign-in for {}. {} presents a different certificate, so it is not the same KVM.",
                known.host(),
                stranger.host()
            )),
            "it should say which sign-in there is, and why it is not this KVM's: {said}"
        );
    }
    {
        let seen = stranger.seen.lock().unwrap();
        assert!(seen.connections >= 5, "it should have looked at the certificate each time");
        assert_eq!((seen.tokens_offered, seen.logins.len(), seen.all.len()), (0, 0, 0), "a KVM that is not the one signed in to must be sent nothing");
    }

    // The KVM signed in to, reached by another name, with something else answering there: the same.
    let name = format!("localhost:{}", known.port);
    known.become_an_impostor();
    let (code, said) = kvmdeck(&dir, &["key", &name, "Enter"], None);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("is not known yet") && said.contains("presents a different certificate"), "{said}");
    let seen = known.seen.lock().unwrap();
    assert_eq!((seen.tokens_offered, seen.all.len()), (0, 0), "the token went to something that only answers at the KVM's other name");

    // A name that cannot be reached at all says that, and still says which sign-in there is.
    let (code, said) = kvmdeck(&dir, &["key", "127.0.0.1:1", "Enter"], None);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("127.0.0.1:1 is not known yet") && said.contains("could not be reached to see whether it is the same KVM"), "{said}");
    assert_eq!(kept(&dir), before, "none of this may change what is kept");
}

#[test]
fn the_report_can_be_typed_on_the_far_computer_and_only_in_harmless_characters() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let (code, said) = kvmdeck(&dir, &["report", &fake.host(), "--type-it"], None);
    assert_eq!(code, 0, "{said}");
    // Put the far computer's keys back together into what was typed there.
    let (mut typed, mut shift) = (String::new(), false);
    for (key, down) in fake.events() {
        match (key.as_str(), down) {
            ("ShiftLeft", state) => shift = state,
            (_, false) => {}
            ("Enter", true) => typed.push('\n'),
            ("Space", true) => typed.push(' '),
            (key, true) => {
                let plain = match key {
                    "Minus" => '-',
                    "Equal" => '=',
                    "Comma" => ',',
                    "Period" => '.',
                    "Slash" => '/',
                    "Semicolon" => ';',
                    k if k.starts_with("Key") => k.chars().last().unwrap().to_ascii_lowercase(),
                    k if k.starts_with("Digit") => k.chars().last().unwrap(),
                    other => panic!("an unexpected key was typed: {other}"),
                };
                typed.push(match (plain, shift) {
                    (';', true) => ':',
                    (c, true) => c.to_ascii_uppercase(),
                    (c, false) => c,
                });
            }
        }
    }
    assert_eq!(fake.seen.lock().unwrap().dropped_for_silence, 0, "the server must not have cut the report off for silence");
    assert!(typed.starts_with("kvmdeck-report: kvmdeck "), "{typed}");
    assert!(typed.ends_with('\n') && typed.matches('\n').count() == 1, "one line, ended with Enter: {typed:?}");
    assert!(typed.contains("own pipeline off: 200") && typed.contains("H.264 route: "), "{typed}");
    assert!(typed.trim_end().chars().all(|c| c.is_ascii_alphanumeric() || " .,:/=-".contains(c)), "only harmless characters may be typed: {typed}");
}

#[test]
fn a_long_text_is_typed_to_the_end_because_the_servers_checks_are_answered_on_the_way() {
    // The server asks "are you there" as the typing goes and cuts off a client that does not answer.
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    let text = "the quick brown fox jumps over the lazy dog ".repeat(3); // about eight seconds of typing
    let (code, said) = kvmdeck(&dir, &["type", &fake.host(), text.trim()], None);
    assert_eq!(code, 0, "{said}");
    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen.dropped_for_silence, 0, "the server cut the typing off for silence");
    assert_eq!(seen.events.iter().filter(|(_, _, down)| *down).count(), text.trim().chars().count(), "every character must have been typed");
}

#[test]
fn a_sign_in_can_be_passed_to_another_computer_over_ssh_without_the_password() {
    let (fake, dir) = (Fake::start(Mode::Normal), settings());
    sign_in(&fake, &dir);
    // A stand-in for ssh: it runs the far command here, with another home folder as "the other computer".
    let other_home = settings();
    let ssh = dir.join("pretend-ssh");
    std::fs::write(&ssh, "#!/bin/sh\nfor last; do :; done\nHOME=\"$PRETEND_FAR_HOME\" exec sh -c \"$last\"\n").unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_kvmdeck"))
        .args(["share-login", &fake.host(), "me@other-computer"])
        .env("XDG_CONFIG_HOME", &dir)
        .env("KVMDECK_SSH", &ssh)
        .env("PRETEND_FAR_HOME", &other_home)
        .output()
        .unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{said}");
    assert!(!said.contains(TOKEN), "the token was printed: {said}");

    // The other computer now has the certificate and the token, private to its user, and nothing else.
    let there = other_home.join(".config/kvmdeck");
    assert_eq!(std::fs::read_to_string(there.join(format!("{}.cert", fake.host()))).unwrap(), fake.fingerprint);
    assert_eq!(std::fs::read_to_string(there.join(format!("{}.token", fake.host()))).unwrap(), TOKEN);
    for file in std::fs::read_dir(&there).unwrap() {
        assert_eq!(file.unwrap().metadata().unwrap().permissions().mode() & 0o077, 0, "a file passed on is readable by others");
    }
    // And it can use the KVM with them.
    let (code, said) = kvmdeck(&other_home.join(".config"), &["check", &fake.host()], None);
    assert_eq!((code, said.trim()), (0, "signed in"));
    let (code, said) = kvmdeck(&other_home.join(".config"), &["key", &fake.host(), "Enter"], None);
    assert_eq!(code, 0, "{said}");
    assert_eq!(fake.events(), pairs(&[("Enter", true), ("Enter", false)]));

    // A computer that says no is reported, not passed over.
    std::fs::write(&ssh, "#!/bin/sh\necho 'Permission denied (publickey).' >&2\nexit 255\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_kvmdeck"))
        .args(["share-login", &fake.host(), "me@other-computer"])
        .env("XDG_CONFIG_HOME", &dir)
        .env("KVMDECK_SSH", &ssh)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Permission denied (publickey)."), "{}", String::from_utf8_lossy(&out.stderr));
}

/// A stand-in for the release page: says which build is newest and its checksum, and hands that build out.
fn release_page(build: Vec<u8>, stated: String) -> String {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let at = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let base = at.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
            while !head.ends_with(b"\r\n\r\n") && std::io::Read::read(&mut stream, &mut byte).unwrap_or(0) == 1 {
                head.push(byte[0]);
            }
            let body = if head.starts_with(b"GET /releases") {
                serde_json::json!([{ "tag_name": "v9.9.9", "prerelease": false, "assets": [
                    { "name": "kvmdeck-x86_64-linux", "browser_download_url": format!("{base}/build"), "digest": format!("sha256:{stated}") }] }])
                .to_string()
                .into_bytes()
            } else {
                build.clone()
            };
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            std::io::Write::write_all(&mut stream, head.as_bytes()).and_then(|()| std::io::Write::write_all(&mut stream, &body)).ok();
        }
    });
    format!("{at}/releases")
}

fn sha256_of(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// A copy of the real program in a folder of its own, as if installed there, and a run of its `update`.
fn installed_copy() -> (std::path::PathBuf, Vec<u8>) {
    let installed = settings().join("kvmdeck");
    std::fs::copy(env!("CARGO_BIN_EXE_kvmdeck"), &installed).unwrap();
    let bytes = std::fs::read(&installed).unwrap();
    (installed, bytes)
}

fn update(installed: &std::path::Path, from: &str) -> (i32, String) {
    let out = Command::new(installed).arg("update").env("KVMDECK_UPDATE_FROM", from).output().unwrap();
    (out.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[test]
fn update_fetches_the_newest_build_checks_it_and_keeps_the_old_one() {
    let (installed, old) = installed_copy();
    let new_build = b"#!/bin/sh\necho 'kvmdeck 9.9.9 (pretend)'\n".to_vec();
    let (code, said) = update(&installed, &release_page(new_build.clone(), sha256_of(&new_build)));
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("updated to kvmdeck 9.9.9 (pretend)"), "{said}");
    assert_eq!(std::fs::read(&installed).unwrap(), new_build, "the new build should be in place");
    assert_eq!(std::fs::metadata(&installed).unwrap().permissions().mode() & 0o111, 0o111, "and it should be runnable");
    assert_eq!(std::fs::read(installed.with_extension("previous")).unwrap(), old, "the build that was in place should be kept");
    assert!(!installed.with_extension("new").exists(), "nothing half-done should be left behind");
}

#[test]
fn update_changes_nothing_when_the_build_does_not_match_its_checksum_or_does_not_run() {
    let (installed, old) = installed_copy();
    let new_build = b"#!/bin/sh\necho 'kvmdeck 9.9.9 (pretend)'\n".to_vec();
    let (code, said) = update(&installed, &release_page(new_build, sha256_of(b"something else")));
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("does not match the checksum"), "{said}");
    assert_eq!(std::fs::read(&installed).unwrap(), old, "a build that fails its checksum must never be put in place");

    let broken = b"#!/bin/sh\nexit 3\n".to_vec();
    let (code, said) = update(&installed, &release_page(broken.clone(), sha256_of(&broken)));
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("does not run on this computer"), "{said}");
    assert_eq!(std::fs::read(&installed).unwrap(), old, "a build that does not run must never be put in place");
    assert!(!installed.with_extension("new").exists() && !installed.with_extension("previous").exists());
}

#[test]
fn update_says_so_when_this_is_already_the_newest_build() {
    let (installed, old) = installed_copy();
    let (code, said) = update(&installed, &release_page(old.clone(), sha256_of(&old)));
    assert_eq!((code, said.trim()), (0, "already the newest build"));
    assert_eq!(std::fs::read(&installed).unwrap(), old);
}
