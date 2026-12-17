//! `kvmdeck look HOST FILE`: one picture of the far screen, written to a file, for a script, an agent or
//! a page that needs to see the far screen without a window.

use crate::{conn, picture};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

/// How good the JPEG written is. Text stays sharp at this; the file is a few hundred kB for a 1440p desktop.
const QUALITY: u8 = 90;

pub fn run(host: &str, file: &str) -> Result<(), String> {
    let kvm = conn::Kvm::open(host)?;
    if !kvm.knows_certificate() {
        return Err(kvm.not_known());
    }
    let (jpeg, switched) = kvm.still_as_a_viewer().map_err(|why| {
        if why == conn::NO_SIGNAL_WHY {
            format!("{why}. If it is asleep, this may wake it: kvmdeck key {host} ShiftLeft")
        } else {
            why
        }
    })?;
    if switched {
        eprintln!("kvmdeck: the KVM was showing its own video (for its web page): switched to its standard video for this look, and back");
    }
    let (width, height, rgb) = picture::decode(&jpeg)?;
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, QUALITY)
        .encode(&rgb, width as u16, height as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| format!("cannot make the picture into a JPEG: {e}"))?;
    write_whole(file, &out)?;
    println!("{file}: the far screen through {host}, {width}x{height}");
    Ok(())
}

/// Write `bytes` to `file` whole or not at all, readable by its owner only (it shows their screen): written
/// beside it, then put in its place.
fn write_whole(file: &str, bytes: &[u8]) -> Result<(), String> {
    let part = format!("{file}.kvmdeck-part");
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&part)
        .and_then(|mut out| out.write_all(bytes))
        .and_then(|_| std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o600)))
        .and_then(|_| std::fs::rename(&part, file));
    written.map_err(|e| {
        std::fs::remove_file(&part).ok();
        format!("cannot write {file}: {e}")
    })
}
