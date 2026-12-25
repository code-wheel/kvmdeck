//! The far screen's picture, made to fit the window.
//!
//! A window is seldom the far screen's own size: a 2560x1440 screen in a 1280x720 window, or across a
//! 3840x2560 one. Taking the nearest dot of the picture for each dot of the window drops whole rows and
//! columns when it shrinks the picture, so a line one dot thin vanishes or breaks up, and repeats some of
//! them but not others when it grows it, so text looks uneven. Here each dot of the window is made from
//! the picture's dots under it instead: their average, weighted by how much of each it covers, when the
//! picture shrinks; a blend of the two nearest each way when it grows. At the picture's own size each dot
//! is the picture's, unchanged, so there it is only copied.

/// How one line of the window's dots is made from a line of the picture's: for each, the first of the
/// picture's dots it takes from, and how much of it and of each after it, out of [`WHOLE`].
struct Taps {
    first: Vec<usize>,
    weights: Vec<Vec<u32>>,
}

/// All of a dot: the weights for each dot of the window add up to this.
const WHOLE: u32 = 1 << 14;

impl Taps {
    /// `to` dots made from `from` (both at least 1).
    fn new(from: usize, to: usize) -> Taps {
        let scale = from as f64 / to as f64;
        let (mut first, mut weights) = (Vec::with_capacity(to), Vec::with_capacity(to));
        for dot in 0..to {
            let shares: Vec<(usize, f64)> = if scale > 1.0 {
                // Shrinking: the picture's dots this one covers, each by how much of it lies under it.
                let (start, end) = (dot as f64 * scale, (dot + 1) as f64 * scale);
                (start.floor() as usize..(end.ceil() as usize).min(from)).map(|i| (i, (end.min(i as f64 + 1.0) - start.max(i as f64)) / scale)).collect()
            } else {
                // Growing: the two nearest of the picture's dots, by how near each is to this one's middle.
                let middle = ((dot as f64 + 0.5) * scale - 0.5).clamp(0.0, (from - 1) as f64);
                let before = (middle.floor() as usize).min(from - 1);
                let share = middle - before as f64;
                if share == 0.0 || before + 1 == from {
                    vec![(before, 1.0)]
                } else {
                    vec![(before, 1.0 - share), (before + 1, share)]
                }
            };
            let shares: Vec<(usize, f64)> = shares.into_iter().filter(|&(_, share)| share > 0.0).collect();
            let mut whole: Vec<u32> = shares.iter().map(|&(_, share)| (share * WHOLE as f64).round() as u32).collect();
            // Rounding can leave the sum a little off WHOLE: the largest share takes the difference.
            let sum: u32 = whole.iter().sum();
            let largest = (0..whole.len()).max_by_key(|&i| whole[i]).unwrap_or(0);
            whole[largest] = (whole[largest] + WHOLE).saturating_sub(sum);
            first.push(shares[0].0);
            weights.push(whole);
        }
        Taps { first, weights }
    }
}

/// A picture (`width` by `height`, three bytes a dot: red, green, blue) made `to.0` by `to.1` dots, into
/// `out`: one u32 a dot (0x00RRGGBB), `stride` of them a row, its first dot at `at`.
pub fn fit(rgb: &[u8], width: u32, height: u32, to: (u32, u32), out: &mut [u32], stride: usize, at: (u32, u32)) {
    let (width, height, to_width, to_height) = (width as usize, height as usize, to.0 as usize, to.1 as usize);
    if width == 0 || height == 0 || to_width == 0 || to_height == 0 || rgb.len() < width * height * 3 {
        return;
    }
    if (width, height) == (to_width, to_height) {
        copy(rgb, width, out, stride, (at.0 as usize, at.1 as usize));
    } else {
        weigh(rgb, (width, height), (to_width, to_height), out, stride, (at.0 as usize, at.1 as usize));
    }
}

/// The picture at its own size: the same dots as `weigh` makes there, for about a twentieth of the work.
fn copy(rgb: &[u8], width: usize, out: &mut [u32], stride: usize, at: (usize, usize)) {
    for (row, source) in out[at.1 * stride..].chunks_mut(stride).zip(rgb.chunks_exact(width * 3)) {
        for (dot, from) in row[at.0..at.0 + width].iter_mut().zip(source.as_chunks::<3>().0) {
            *dot = (from[0] as u32) << 16 | (from[1] as u32) << 8 | from[2] as u32;
        }
    }
}

/// The picture at any other size, each dot blended from those under it. Its rows are shared out between a
/// few threads.
fn weigh(rgb: &[u8], (width, height): (usize, usize), (to_width, to_height): (usize, usize), out: &mut [u32], stride: usize, at: (usize, usize)) {
    #[cfg(test)]
    tests::WEIGHED.set(tests::WEIGHED.get() + 1);
    let (across, down) = (Taps::new(width, to_width), Taps::new(height, to_height));
    let rows = &mut out[at.1 * stride..];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let band = to_height.div_ceil(threads);
    std::thread::scope(|scope| {
        for (n, rows) in rows.chunks_mut(band * stride).enumerate().take(threads) {
            let (across, down) = (&across, &down);
            scope.spawn(move || {
                // One row of the picture, blended from the rows under the window's row: three u32s a dot.
                let mut line = vec![0u32; width * 3];
                for (i, row) in rows.chunks_mut(stride).enumerate() {
                    let y = n * band + i;
                    if y >= to_height {
                        break;
                    }
                    line.fill(0);
                    for (k, &weight) in down.weights[y].iter().enumerate() {
                        let source = &rgb[(down.first[y] + k) * width * 3..][..width * 3];
                        for (sum, &value) in line.iter_mut().zip(source) {
                            *sum += value as u32 * weight;
                        }
                    }
                    for (x, dot) in row[at.0..at.0 + to_width].iter_mut().enumerate() {
                        let (mut red, mut green, mut blue) = (0u64, 0u64, 0u64);
                        for (k, &weight) in across.weights[x].iter().enumerate() {
                            let from = &line[(across.first[x] + k) * 3..][..3];
                            red += from[0] as u64 * weight as u64;
                            green += from[1] as u64 * weight as u64;
                            blue += from[2] as u64 * weight as u64;
                        }
                        let byte = |sum: u64| ((sum + (WHOLE as u64 * WHOLE as u64) / 2) / (WHOLE as u64 * WHOLE as u64)).min(255) as u32;
                        *dot = byte(red) << 16 | byte(green) << 8 | byte(blue);
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// How many pictures this test has had weighed, not copied.
        pub static WEIGHED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn at_its_own_size_the_picture_is_copied_and_comes_out_as_weighing_it_would() {
        let (width, height) = (37, 21);
        let rgb: Vec<u8> = (0..width * height * 3).map(|i| (i * 31 % 256) as u8).collect();
        let (mut copied, mut weighed) = (vec![7u32; 45 * 30], vec![7u32; 45 * 30]);
        fit(&rgb, width as u32, height as u32, (width as u32, height as u32), &mut copied, 45, (3, 4));
        assert_eq!(WEIGHED.get(), 0, "at its own size there is nothing to weigh");
        weigh(&rgb, (width, height), (width, height), &mut weighed, 45, (3, 4));
        assert!(copied == weighed, "the copy differs from the weighed picture");
        // One dot off either way is another size, and is weighed.
        fit(&rgb, width as u32, height as u32, (width as u32, height as u32 - 1), &mut copied, 45, (3, 4));
        fit(&rgb, width as u32, height as u32, (width as u32 - 1, height as u32), &mut copied, 45, (3, 4));
        assert_eq!(WEIGHED.get(), 3);
    }

    /// A picture of grey dots, one row, made `to` dots across and one down: the greys that come out.
    fn grey_row(greys: &[u8], to: u32) -> Vec<u8> {
        let rgb: Vec<u8> = greys.iter().flat_map(|&g| [g, g, g]).collect();
        let mut out = vec![0u32; to as usize];
        fit(&rgb, greys.len() as u32, 1, (to, 1), &mut out, to as usize, (0, 0));
        out.iter().map(|&dot| (dot & 0xff) as u8).collect()
    }

    #[test]
    fn at_its_own_size_the_picture_is_unchanged() {
        let rgb: Vec<u8> = (0..4 * 3 * 3).map(|i| (i * 7 % 256) as u8).collect();
        let mut out = vec![0u32; 4 * 3];
        fit(&rgb, 4, 3, (4, 3), &mut out, 4, (0, 0));
        let back: Vec<u8> = out.iter().flat_map(|&dot| [(dot >> 16) as u8, (dot >> 8) as u8, dot as u8]).collect();
        assert_eq!(back, rgb);
    }

    #[test]
    fn a_line_one_dot_thin_still_shows_when_the_picture_is_halved() {
        // Taking the nearest dot kept only the even columns here: all black, and the white lines were gone.
        assert_eq!(grey_row(&[0, 255, 0, 255], 2), [128, 128]);
        assert_eq!(grey_row(&[10, 20, 30, 40, 50, 60], 3), [15, 35, 55]);
    }

    #[test]
    fn shrinking_by_an_odd_amount_weighs_each_dot_by_how_much_of_it_is_covered() {
        // Three dots into two: the middle one is shared half and half.
        assert_eq!(grey_row(&[0, 90, 180], 2), [30, 150]);
    }

    #[test]
    fn growing_blends_between_the_nearest_dots_and_keeps_the_ends() {
        assert_eq!(grey_row(&[0, 200], 4), [0, 50, 150, 200]);
        assert_eq!(grey_row(&[100], 5), [100; 5]);
    }

    #[test]
    fn every_dot_of_the_window_takes_a_whole_dot_of_the_picture() {
        for (from, to) in [(2560, 1280), (2560, 3840), (1440, 2160), (2560, 1913), (7, 3), (3, 7), (5, 5)] {
            let taps = Taps::new(from, to);
            for (first, weights) in taps.first.iter().zip(&taps.weights) {
                assert_eq!(weights.iter().sum::<u32>(), WHOLE, "{from} to {to}");
                assert!(first + weights.len() <= from, "{from} to {to}: past the picture's edge");
            }
        }
    }

    #[test]
    fn it_draws_only_where_it_is_told_and_leaves_the_rest() {
        let rgb = vec![255u8; 2 * 2 * 3];
        let mut out = vec![7u32; 5 * 4];
        fit(&rgb, 2, 2, (2, 2), &mut out, 5, (1, 1));
        let white = 0x00ff_ffff;
        assert_eq!(out, [7, 7, 7, 7, 7, 7, white, white, 7, 7, 7, white, white, 7, 7, 7, 7, 7, 7, 7]);
    }

    #[test]
    fn colours_stay_apart() {
        let rgb = [255, 0, 0, 0, 0, 255];
        let mut out = vec![0u32; 1];
        fit(&rgb, 2, 1, (1, 1), &mut out, 1, (0, 0));
        assert_eq!(out, [0x0080_0080]);
    }
}
