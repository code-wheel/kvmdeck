//! The strip under the picture: a box to tick for sharing copy and paste, and how that is going. The picture
//! above it is the far computer's; the strip is this window's own, and nothing done in it reaches the far one.

/// The letters, drawn beforehand by assets/make-letters.py, so no font has to be found on the computer.
const LETTERS: &[u8] = include_bytes!("../assets/letters.bin");
const HOW_MANY: usize = 95;

/// How tall the strip is on a desktop at a scale of 1.
pub const TALL: f64 = 28.0;
const LABEL: &str = "Share copy and paste";

const BACK: u32 = 0x002B_2B2B;
const EDGE: u32 = 0x0045_4545;
const TEXT: u32 = 0x00E6_E6E6;
const QUIET: u32 = 0x00A0_A0A0;
const TICKED: u32 = 0x0033_9C8F;
const TROUBLE: u32 = 0x00F0_B040;

/// How sharing the clipboard is going, as the strip says it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State<'a> {
    Off,
    /// It was asked for, and the window has not been told which computer the far one is.
    NotSetUp,
    Starting,
    On,
    Failed(&'a str),
}

impl State<'_> {
    fn ticked(self) -> bool {
        !matches!(self, State::Off | State::NotSetUp)
    }

    fn words(self) -> (String, u32) {
        match self {
            State::Off => (String::new(), QUIET),
            State::NotSetUp => ("To set it up, open the window once with: --clipboard YOU@FAR-COMPUTER".into(), TROUBLE),
            State::Starting => ("connecting...".into(), QUIET),
            State::On => ("on, both ways, text only".into(), QUIET),
            State::Failed(why) => (format!("not working, trying again: {why}"), TROUBLE),
        }
    }
}

/// One size of the letters.
struct Letters {
    size: u32,
    tall: usize,
    wide: &'static [u8],
    ink: &'static [u8],
}

fn sizes() -> Vec<Letters> {
    let mut rest = &LETTERS[1..];
    let mut sizes = vec![];
    for _ in 0..LETTERS[0] {
        let (head, more) = rest.split_at(2);
        let (wide, more) = more.split_at(HOW_MANY);
        let across: usize = wide.iter().map(|w| *w as usize).sum();
        let (ink, more) = more.split_at(across * head[1] as usize);
        sizes.push(Letters { size: head[0] as u32, tall: head[1] as usize, wide, ink });
        rest = more;
    }
    sizes
}

/// The size nearest to what this desktop's scale asks for.
fn letters(scale: f64) -> Letters {
    let want = 13.0 * scale;
    sizes().into_iter().min_by(|a, b| (a.size as f64 - want).abs().total_cmp(&(b.size as f64 - want).abs())).expect("letters.bin holds a size")
}

fn place_of(letter: char) -> usize {
    let at = (letter as usize).wrapping_sub(32);
    if at < HOW_MANY {
        at
    } else {
        '?' as usize - 32
    }
}

impl Letters {
    fn width(&self, text: &str) -> usize {
        text.chars().map(|c| self.wide[place_of(c)] as usize).sum()
    }

    /// As much of a text as fits, with dots where it was cut.
    fn fit(&self, text: &str, room: usize) -> String {
        if self.width(text) <= room {
            return text.to_string();
        }
        let mut cut: String = text.to_string();
        while !cut.is_empty() && self.width(&cut) + self.width("...") > room {
            cut.pop();
        }
        if cut.is_empty() {
            cut
        } else {
            format!("{}...", cut.trim_end())
        }
    }

    /// Draws a text with its left end and its line's top at `at`.
    fn draw(&self, on: &mut Canvas, at: (i32, i32), text: &str, colour: u32) {
        let across: usize = self.wide.iter().map(|w| *w as usize).sum();
        let mut x = at.0;
        for c in text.chars() {
            let which = place_of(c);
            let from: usize = self.wide[..which].iter().map(|w| *w as usize).sum();
            for row in 0..self.tall {
                for dot in 0..self.wide[which] as usize {
                    on.dot(x + dot as i32, at.1 + row as i32, colour, self.ink[row * across + from + dot] as f64 / 255.0);
                }
            }
            x += self.wide[which] as i32;
        }
    }
}

/// The window's dots, a row after another.
struct Canvas<'a> {
    dots: &'a mut [u32],
    across: usize,
}

impl Canvas<'_> {
    fn dot(&mut self, x: i32, y: i32, colour: u32, much: f64) {
        if x < 0 || y < 0 || x as usize >= self.across || much <= 0.0 {
            return;
        }
        if let Some(dot) = self.dots.get_mut(y as usize * self.across + x as usize) {
            let part = |shift: u32| {
                let (under, over) = ((*dot >> shift & 0xFF) as f64, (colour >> shift & 0xFF) as f64);
                ((under + (over - under) * much.min(1.0)).round() as u32) << shift
            };
            *dot = part(16) | part(8) | part(0);
        }
    }

    fn fill(&mut self, (left, top, wide, tall): (i32, i32, i32, i32), colour: u32) {
        for y in top..top + tall {
            for x in left..left + wide {
                self.dot(x, y, colour, 1.0);
            }
        }
    }

    /// A line with soft edges, `thick` across.
    fn line(&mut self, from: (f64, f64), to: (f64, f64), thick: f64, colour: u32) {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let long = (dx * dx + dy * dy).max(f64::EPSILON);
        let reach = thick / 2.0 + 1.0;
        for y in (from.1.min(to.1) - reach).floor() as i32..=(from.1.max(to.1) + reach).ceil() as i32 {
            for x in (from.0.min(to.0) - reach).floor() as i32..=(from.0.max(to.0) + reach).ceil() as i32 {
                let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                let along = (((px - from.0) * dx + (py - from.1) * dy) / long).clamp(0.0, 1.0);
                let off = (px - from.0 - along * dx).hypot(py - from.1 - along * dy);
                self.dot(x, y, colour, thick / 2.0 + 0.5 - off);
            }
        }
    }
}

pub fn height(scale: f64) -> u32 {
    (TALL * scale).round() as u32
}

/// The box: its left edge, its top within the strip, and its side.
fn the_box(scale: f64) -> (i32, i32, i32) {
    let side = (14.0 * scale).round() as i32;
    ((10.0 * scale).round() as i32, (height(scale) as i32 - side) / 2, side)
}

/// Where the label starts, and where it ends.
fn label(scale: f64) -> (i32, i32) {
    let (left, _, side) = the_box(scale);
    let start = left + side + (8.0 * scale).round() as i32;
    (start, start + letters(scale).width(LABEL) as i32)
}

/// Is this place in the window on the box or its label? Either ticks it.
pub fn on_the_box(at: (f64, f64), window: (u32, u32), scale: f64) -> bool {
    let top = window.1.saturating_sub(height(scale)) as f64;
    at.1 >= top && at.1 < window.1 as f64 && at.0 >= 0.0 && at.0 < label(scale).1 as f64 + 6.0 * scale
}

/// Draws the strip over the bottom rows of the window. `lit`: the mouse is on the box.
pub fn draw(dots: &mut [u32], window: (u32, u32), scale: f64, state: State, lit: bool) {
    let (across, tall) = (window.0 as i32, height(scale) as i32);
    let top = window.1 as i32 - tall;
    if top < 0 || dots.len() != window.0 as usize * window.1 as usize {
        return;
    }
    let mut on = Canvas { dots, across: across as usize };
    on.fill((0, top, across, tall), BACK);
    on.fill((0, top, across, 1), EDGE);

    let (left, down, side) = the_box(scale);
    let (y, line) = (top + down, (1.5 * scale).round().max(1.0) as i32);
    let ticked = state.ticked();
    on.fill(
        (left, y, side, side),
        if ticked {
            TICKED
        } else if lit {
            TEXT
        } else {
            QUIET
        },
    );
    if ticked {
        let at = |x: f64, y_in: f64| (left as f64 + side as f64 * x, y as f64 + side as f64 * y_in);
        on.line(at(0.22, 0.52), at(0.42, 0.72), 1.8 * scale, 0x00FF_FFFF);
        on.line(at(0.42, 0.72), at(0.79, 0.29), 1.8 * scale, 0x00FF_FFFF);
    } else {
        on.fill((left + line, y + line, side - 2 * line, side - 2 * line), BACK);
    }

    let letters = letters(scale);
    let (start, end) = label(scale);
    let row = top + (tall - letters.tall as i32) / 2;
    letters.draw(&mut on, (start, row), LABEL, if lit { 0x00FF_FFFF } else { TEXT });
    let (words, colour) = state.words();
    let from = end + (14.0 * scale).round() as i32;
    let room = (across - from - (10.0 * scale).round() as i32).max(0) as usize;
    letters.draw(&mut on, (from, row), &letters.fit(&words, room), colour);
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: (u32, u32) = (900, 200);

    fn drawn(scale: f64, state: State, lit: bool) -> Vec<u32> {
        let mut dots = vec![0x0012_3456; (WINDOW.0 * WINDOW.1) as usize];
        draw(&mut dots, WINDOW, scale, state, lit);
        dots
    }

    #[test]
    fn the_letters_file_holds_every_size_whole() {
        let sizes = sizes();
        assert_eq!(sizes.iter().map(|s| s.size).collect::<Vec<_>>(), [13, 16, 20, 26]);
        let held: usize = sizes.iter().map(|s| 2 + HOW_MANY + s.ink.len()).sum();
        assert_eq!(LETTERS.len(), 1 + held, "nothing left over: the file and this program agree on its shape");
        for s in &sizes {
            assert!(s.tall <= height(s.size as f64 / 13.0) as usize, "a line of size {} fits the strip", s.size);
            assert_eq!(s.width("il"), s.wide['i' as usize - 32] as usize + s.wide['l' as usize - 32] as usize);
        }
    }

    #[test]
    fn the_strip_covers_its_own_rows_and_none_of_the_picture() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let dots = drawn(scale, State::On, false);
            let above = ((WINDOW.1 - height(scale)) * WINDOW.0) as usize;
            assert!(dots[..above].iter().all(|d| *d == 0x0012_3456), "the picture is left alone at {scale}");
            assert!(dots[above..].iter().all(|d| *d != 0x0012_3456), "and the strip is covered at {scale}");
        }
    }

    #[test]
    fn a_ticked_box_an_empty_one_and_each_piece_of_news_look_different() {
        let looks = [State::Off, State::NotSetUp, State::Starting, State::On, State::Failed("no such computer")];
        for (i, a) in looks.iter().enumerate() {
            for b in &looks[i + 1..] {
                assert_ne!(drawn(1.0, *a, false), drawn(1.0, *b, false), "{a:?} and {b:?}");
            }
        }
        let (left, down, side) = the_box(1.0);
        let corner = ((WINDOW.1 as i32 - height(1.0) as i32 + down + side - 3) * WINDOW.0 as i32 + left + side - 3) as usize;
        assert_eq!((drawn(1.0, State::On, false)[corner], drawn(1.0, State::Off, false)[corner]), (TICKED, BACK));
    }

    #[test]
    fn the_box_and_its_label_are_clicked_and_nothing_else_is() {
        let on = |x: f64, y: f64| on_the_box((x, y), WINDOW, 1.0);
        let top = (WINDOW.1 - height(1.0)) as f64;
        assert!(on(16.0, top + 14.0) && on(label(1.0).1 as f64 - 2.0, top + 14.0) && on(0.0, WINDOW.1 as f64 - 1.0));
        assert!(!on(16.0, top - 1.0), "the picture's last row is the far computer's");
        assert!(!on(label(1.0).1 as f64 + 40.0, top + 14.0), "nor the words after the label");
        assert!(!on(16.0, WINDOW.1 as f64), "nor below the window");
    }

    #[test]
    fn a_long_reason_is_cut_to_the_room_there_is_and_odd_letters_do_not_stop_it() {
        let letters = letters(1.0);
        let long = "ssh: connect to host far-computer port 22: No route to host, and more than that";
        let cut = letters.fit(long, 200);
        assert!(letters.width(&cut) <= 200 && cut.ends_with("...") && long.starts_with(cut.trim_end_matches('.')), "{cut}");
        assert_eq!(letters.fit("short", 200), "short");
        assert_eq!(letters.fit(long, 3), "");
        drawn(1.0, State::Failed("na\u{ef}ve \u{65e5}\u{672c}\ttab"), true);
        // A window too low for the strip, and buffers of another size: nothing is drawn, and nothing breaks.
        draw(&mut [0; 40], (10, 4), 1.0, State::On, false);
        draw(&mut [0; 7], WINDOW, 1.0, State::On, false);
    }
}
