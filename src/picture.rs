//! A KVM's still pictures (JPEGs), read in the screen's own colours.
//!
//! A JPEG says nothing about its range, and a JPEG reader takes it as full range: black at 0, white at
//! 255. A Comet's stills hold limited range: black at 16, white at 235 (measured 2026-12-13 and
//! 2026-12-16, a 2560x1440 desktop). Read as they are, they look pale: black as dark grey, white as light
//! grey. Its video is the same, and the video's decoder already reads it as limited range (BT.601), so
//! stills are read the same way here and the two look alike. One fixed rule, as for the video: a KVM
//! that sent full-range stills would lose its darkest and lightest shades (see ROADMAP, Known gaps).

/// A KVM's JPEG as the screen's own colours: width, height, and three bytes a dot (red, green, blue).
pub fn decode(jpeg: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut decoder = zune_jpeg::JpegDecoder::new(jpeg);
    let mut rgb = decoder.decode().map_err(|e| format!("the picture could not be read: {e}"))?;
    let info = decoder.info().ok_or("the picture has no size")?;
    let (width, height) = (info.width as u32, info.height as u32);
    if width == 0 || height == 0 || rgb.len() != (width * height * 3) as usize {
        return Err("the picture is not in a form kvmdeck can read".into());
    }
    full_range(&mut rgb);
    Ok((width, height, rgb))
}

/// Stretch colours read from limited range to full range, in place: brightness from 16..235 to 0..255
/// and colour from 16..240 to 0..255, as the video's BT.601 formula does. Done on the dots a JPEG reader
/// gives (its formula and BT.601 differ only in those two scales), in whole numbers, since a live run of
/// pictures passes through here too.
pub fn full_range(rgb: &mut [u8]) {
    for dot in rgb.as_chunks_mut::<3>().0 {
        // Brightness, in 256ths: 0.299 red + 0.587 green + 0.114 blue.
        let luma = (19595 * dot[0] as i32 + 38470 * dot[1] as i32 + 7471 * dot[2] as i32) >> 8;
        // 255/219 and 255/224, in 256ths.
        let bright = (luma - (16 << 8)) * 298;
        for c in dot.iter_mut() {
            let shade = (((*c as i32) << 8) - luma) * 291;
            *c = ((bright + shade + (1 << 15)) >> 16).clamp(0, 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dot in limited range, as a JPEG reader would give it: from full-range red, green and blue, through
    /// BT.601 limited-range brightness and colour, read back with the JPEG formula.
    fn as_a_comet_sends(r: f32, g: f32, b: f32) -> [u8; 3] {
        let y = 0.299 * r + 0.587 * g + 0.114 * b;
        let (cb, cr) = ((b - y) / 1.772, (r - y) / 1.402);
        let (y, cb, cr) = (16.0 + y * 219.0 / 255.0, cb * 224.0 / 255.0, cr * 224.0 / 255.0);
        let (r, b) = (y + 1.402 * cr, y + 1.772 * cb);
        let g = (y - 0.299 * r - 0.114 * b) / 0.587;
        [r, g, b].map(|v| v.round().clamp(0.0, 255.0) as u8)
    }

    #[test]
    fn black_and_white_come_out_black_and_white() {
        let mut rgb = [16, 16, 16, 235, 235, 235];
        full_range(&mut rgb);
        assert_eq!(rgb, [0, 0, 0, 255, 255, 255]);
    }

    #[test]
    fn colours_come_back_as_they_were_on_the_far_screen() {
        for want in [[220u8, 30, 30], [30, 200, 30], [30, 30, 220], [240, 240, 240], [128, 128, 128], [255, 255, 0], [0, 0, 0], [255, 255, 255]] {
            let mut dot = as_a_comet_sends(want[0] as f32, want[1] as f32, want[2] as f32);
            let pale = dot;
            full_range(&mut dot);
            for i in 0..3 {
                assert!((dot[i] as i32 - want[i] as i32).abs() <= 2, "{want:?} came in as {pale:?} and came out as {dot:?}");
            }
        }
    }

    #[test]
    fn darker_than_black_and_brighter_than_white_stay_in_range() {
        let mut rgb = [0, 0, 0, 255, 255, 255, 255, 0, 255];
        full_range(&mut rgb);
        assert_eq!(&rgb[..6], &[0, 0, 0, 255, 255, 255]);
    }
}
