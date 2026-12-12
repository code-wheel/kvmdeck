//! Looking at what a KVM's video route really sends, without decoding it: is it H.264 or H.265, and does it
//! carry the stream header a decoder needs? This is what turns "no picture" into a reason.

/// The units ("NALs") a frame is made of. Each starts after a 00 00 01 marker; the marker is left out.
pub fn units(frame: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= frame.len() {
        if frame[at] == 0 && frame[at + 1] == 0 && frame[at + 2] == 1 {
            starts.push(at + 3);
            at += 3;
        } else {
            at += 1;
        }
    }
    let mut out = Vec::new();
    for (i, start) in starts.iter().enumerate() {
        let mut end = starts.get(i + 1).map_or(frame.len(), |next| next - 3);
        while end > *start && frame[end - 1] == 0 {
            end -= 1; // the zeros before the next marker belong to the marker
        }
        if end > *start {
            out.push(&frame[*start..end]);
        }
    }
    out
}

/// What kind of video a run of frames is.
#[derive(Debug, PartialEq)]
pub enum Kind {
    /// H.264. `header`: a stream header (SPS) was among the frames, and what it says (profile, level).
    H264 {
        header: Option<(u8, u8)>,
    },
    H265,
    /// Not marked up the way either is.
    Unknown,
}

/// Tell H.264 from H.265 by how the units are labelled. In H.265 every unit starts with two label bytes, and
/// the second is 1 for ordinary video; in H.264 there is one label byte and what follows is rarely 1.
pub fn kind(frames: &[Vec<u8>]) -> Kind {
    let all: Vec<&[u8]> = frames.iter().flat_map(|f| units(f)).filter(|u| u.len() >= 2).collect();
    if all.is_empty() {
        return Kind::Unknown;
    }
    let like_h265 = all.iter().filter(|u| u[0] & 0x81 == 0 && u[1] == 1).count();
    if like_h265 * 2 > all.len() {
        return Kind::H265;
    }
    // H.264: the label's low five bits say what the unit is. 7 is the stream header (SPS), 1 and 5 are picture.
    let known = all.iter().filter(|u| u[0] & 0x80 == 0 && matches!(u[0] & 0x1f, 1 | 5 | 6 | 7 | 8 | 9)).count();
    if known * 2 <= all.len() {
        return Kind::Unknown;
    }
    let header = all.iter().find(|u| u[0] & 0x1f == 7 && u.len() >= 4).map(|u| (u[1], u[3]));
    Kind::H264 { header }
}

/// The reason, in plain words, that a run of frames gave no picture.
pub fn why_no_picture(frames: &[Vec<u8>]) -> String {
    match kind(frames) {
        Kind::H265 => "the KVM is sending H.265 video here, not H.264".into(),
        Kind::H264 { header: None } => "its H.264 never included the stream header a decoder needs to begin".into(),
        Kind::H264 { header: Some((profile, level)) } => {
            format!("its H.264 (profile {profile}, level {}.{}) is a kind the built-in decoder could not read", level / 10, level % 10)
        }
        Kind::Unknown if frames.is_empty() => "no frames came".into(),
        Kind::Unknown => "what it sends is not marked up as H.264 or H.265".into(),
    }
}

/// The first bytes of a frame, for a report.
pub fn first_bytes(frame: &[u8]) -> String {
    frame.iter().take(10).map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: &[u8] = &[0, 0, 0, 1, 0x67, 100, 0, 51, 0xac, 0x2b];
    const PPS: &[u8] = &[0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80];
    const IDR: &[u8] = &[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00, 0x33];
    const SLICE: &[u8] = &[0, 0, 1, 0x41, 0x9a, 0x24, 0x6c];

    fn h264_key() -> Vec<u8> {
        [SPS, PPS, IDR].concat()
    }

    #[test]
    fn a_frame_is_cut_into_its_units_at_the_markers() {
        let frame = h264_key();
        let found = units(&frame);
        assert_eq!(found.len(), 3);
        assert_eq!(found[0], &SPS[4..]);
        assert_eq!(found[1], &PPS[4..]);
        assert_eq!(found[2], &IDR[4..]);
        assert_eq!(units(SLICE), vec![&SLICE[3..]], "the short marker counts too");
        assert!(units(&[1, 2, 3, 4]).is_empty(), "no marker, no units");
        assert!(units(&[]).is_empty());
    }

    #[test]
    fn h264_with_its_header_is_known_and_its_profile_and_level_read() {
        assert_eq!(kind(&[h264_key(), SLICE.to_vec()]), Kind::H264 { header: Some((100, 51)) });
        assert!(why_no_picture(&[h264_key()]).contains("profile 100, level 5.1"));
    }

    #[test]
    fn h264_that_never_brings_its_header_is_said_to_lack_it() {
        let frames = vec![SLICE.to_vec(); 5];
        assert_eq!(kind(&frames), Kind::H264 { header: None });
        assert!(why_no_picture(&frames).contains("never included the stream header"));
    }

    #[test]
    fn h265_is_told_from_h264() {
        // H.265: stream headers are kinds 32, 33, 34 (first label byte 0x40, 0x42, 0x44), picture is 19 or 1.
        let key = [&[0, 0, 0, 1, 0x40, 1, 0x0c][..], &[0, 0, 0, 1, 0x42, 1, 1], &[0, 0, 0, 1, 0x44, 1, 0xc1], &[0, 0, 0, 1, 0x26, 1, 0xaf]].concat();
        let later = vec![0, 0, 0, 1, 0x02, 1, 0xd0, 0x09];
        assert_eq!(kind(&[key.clone(), later.clone()]), Kind::H265);
        assert_eq!(kind(&[later]), Kind::H265, "even with no header in sight");
        assert!(why_no_picture(&[key]).contains("H.265"));
    }

    #[test]
    fn nothing_and_nonsense_are_called_what_they_are() {
        assert_eq!(kind(&[]), Kind::Unknown);
        assert!(why_no_picture(&[]).contains("no frames came"));
        assert_eq!(kind(&[vec![9, 9, 9, 9, 9, 9]]), Kind::Unknown);
        assert_eq!(kind(&[vec![0, 0, 1, 0xff, 0xff, 0xff]]), Kind::Unknown);
    }
}
