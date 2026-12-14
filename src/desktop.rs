//! The icon, and the two small files a desktop needs before it shows that icon for kvmdeck's window.
//!
//! A window can carry its own icon, and on many desktops that is all it takes. GNOME no longer looks at it:
//! it shows a window the icon of the program the window belongs to, and it finds that in a "desktop entry"
//! whose window class is the window's own. So the window is given the class `kvmdeck`, and `kvmdeck view`
//! keeps an entry of that name, and the picture it points at, in the user's own data folder. The entry
//! starts nothing and is hidden from the list of programs: kvmdeck is run from a terminal.

use std::path::{Path, PathBuf};

/// The window's class on X11 and its app id on Wayland; also the name of the entry and of its picture.
pub const NAME: &str = "kvmdeck";

/// How many dots the icon is, across and down.
pub const ICON_SIZE: u32 = 256;

/// The icon as plain bytes, four a dot: red, green, blue, see-through. Drawn by `assets/make-icon.py`.
pub const ICON_RGBA: &[u8] = include_bytes!("../assets/icon-256.rgba");

/// The same picture as a PNG file, which is what a desktop reads.
const ICON_PNG: &[u8] = include_bytes!("../assets/icon-256.png");

/// Where a desktop looks for a user's own entries and icons.
fn data_home() -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    set("XDG_DATA_HOME").or_else(|| set("HOME").map(|home| home.join(".local/share")))
}

/// The entry that ties the window to its icon.
fn entry(icon: &str) -> String {
    // In an entry a backslash starts an escape, so one in a path has to be doubled.
    let icon = icon.replace('\\', "\\\\");
    format!(
        "# Written by kvmdeck so that its window shows its icon. It starts nothing and is hidden from the\n\
         # list of programs: kvmdeck is run from a terminal. `kvmdeck view` writes it again if it is gone.\n\
         [Desktop Entry]\n\
         Type=Application\n\
         Name=kvmdeck\n\
         Comment=A window on a computer behind a remote KVM\n\
         Exec=kvmdeck\n\
         Icon={icon}\n\
         StartupWMClass={NAME}\n\
         NoDisplay=true\n"
    )
}

/// Make `path` hold `bytes`, unless it does already. Says whether anything was written.
fn keep(path: &Path, bytes: &[u8]) -> Result<bool, String> {
    if std::fs::read(path).is_ok_and(|have| have == bytes) {
        return Ok(false);
    }
    let folder = path.parent().ok_or_else(|| format!("{} is in no folder", path.display()))?;
    std::fs::create_dir_all(folder).map_err(|e| format!("cannot make {}: {e}", folder.display()))?;
    // Beside it first, then swap the name: a desktop reading at that moment sees the old file or the new one.
    let beside = path.with_extension("new");
    std::fs::write(&beside, bytes).map_err(|e| format!("cannot write {}: {e}", beside.display()))?;
    std::fs::rename(&beside, path).map_err(|e| format!("cannot put {} in place: {e}", path.display()))?;
    Ok(true)
}

/// Put the icon and the entry under `data`, where they are not there already just as this build writes them.
/// Gives the entry's and the icon's paths when it wrote either, so that it can be said once and not every time.
pub fn settle_in(data: &Path) -> Result<Option<(PathBuf, PathBuf)>, String> {
    let icon = data.join("icons/hicolor").join(format!("{ICON_SIZE}x{ICON_SIZE}")).join("apps").join(format!("{NAME}.png"));
    let entry_path = data.join("applications").join(format!("{NAME}.desktop"));
    // The entry names the picture by its whole path, so nothing depends on an icon list being up to date.
    let named = icon.to_str().ok_or_else(|| format!("{} cannot be written in an entry", icon.display()))?;
    let wrote_icon = keep(&icon, ICON_PNG)?;
    let wrote_entry = keep(&entry_path, entry(named).as_bytes())?;
    Ok((wrote_icon || wrote_entry).then_some((entry_path, icon)))
}

/// The same, in the user's own data folder. With no such folder to be found there is nothing to do.
pub fn settle() -> Result<Option<(PathBuf, PathBuf)>, String> {
    match data_home() {
        Some(data) => settle_in(&data),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kvmdeck-desktop-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        dir
    }

    #[test]
    fn the_icon_is_the_size_it_says_and_both_files_are_what_they_claim() {
        assert_eq!(ICON_RGBA.len(), (ICON_SIZE * ICON_SIZE * 4) as usize, "four bytes a dot");
        assert!(ICON_PNG.starts_with(b"\x89PNG\r\n\x1a\n"), "the desktop's copy should be a PNG file");
        // A PNG says its own size in bytes 16 to 24: the two copies must be of one size.
        let said = |at: usize| u32::from_be_bytes(ICON_PNG[at..at + 4].try_into().unwrap());
        assert_eq!((said(16), said(20)), (ICON_SIZE, ICON_SIZE));
        // The corners are see-through (the tile is rounded) and the middle is not.
        let see_through = |x: u32, y: u32| ICON_RGBA[((y * ICON_SIZE + x) * 4 + 3) as usize];
        assert_eq!((see_through(0, 0), see_through(ICON_SIZE - 1, ICON_SIZE - 1)), (0, 0));
        assert_eq!(see_through(ICON_SIZE / 2, ICON_SIZE / 2), 255);
    }

    #[test]
    fn the_entry_and_the_icon_are_written_once_and_put_right_if_they_change() {
        let data = scratch("settle");
        let (entry_path, icon) = settle_in(&data).unwrap().expect("the first time, both are written");
        assert_eq!(entry_path, data.join("applications/kvmdeck.desktop"));
        assert_eq!(icon, data.join("icons/hicolor/256x256/apps/kvmdeck.png"));
        assert_eq!(std::fs::read(&icon).unwrap(), ICON_PNG);
        let text = std::fs::read_to_string(&entry_path).unwrap();
        for line in ["[Desktop Entry]", "Type=Application", "Name=kvmdeck", "StartupWMClass=kvmdeck", "NoDisplay=true"] {
            assert!(text.lines().any(|l| l == line), "the entry should have the line {line:?}: {text}");
        }
        assert!(text.lines().any(|l| l == format!("Icon={}", icon.display())), "the entry should name the picture by its whole path: {text}");

        assert_eq!(settle_in(&data).unwrap(), None, "the second time there is nothing to write, and nothing to say");

        // An entry from an older build, or one that was damaged, is put right; so is a missing picture.
        std::fs::write(&entry_path, "[Desktop Entry]\nName=something else\n").unwrap();
        std::fs::remove_file(&icon).unwrap();
        assert!(settle_in(&data).unwrap().is_some());
        assert_eq!(std::fs::read_to_string(&entry_path).unwrap(), text);
        assert_eq!(std::fs::read(&icon).unwrap(), ICON_PNG);
        assert!(!entry_path.with_extension("new").exists() && !icon.with_extension("new").exists(), "nothing half-written is left behind");
        std::fs::remove_dir_all(&data).ok();
    }

    #[test]
    fn a_folder_that_cannot_be_written_is_an_error_that_says_which() {
        let data = scratch("blocked");
        std::fs::create_dir_all(&data).unwrap();
        // A plain file where the folder should go.
        std::fs::write(data.join("icons"), "in the way").unwrap();
        let why = settle_in(&data).unwrap_err();
        assert!(why.contains("cannot make") && why.contains("icons"), "{why}");
        std::fs::remove_dir_all(&data).ok();
    }

    #[test]
    fn a_backslash_in_the_path_is_doubled_in_the_entry() {
        assert!(entry("/home/a\\b/kvmdeck.png").contains("Icon=/home/a\\\\b/kvmdeck.png\n"));
    }
}
