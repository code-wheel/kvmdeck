//! `kvmdeck update`: fetch the newest build from the project's release page and put it in place of this one.
//!
//! Nothing is swapped in unless it matches the checksum the release page states and it runs. The build that
//! was in place is kept beside it as `kvmdeck.previous`.

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use sha2::{Digest, Sha256};

const RELEASES: &str = "https://api.github.com/repos/code-wheel/kvmdeck/releases?per_page=10";
const BUILD: &str = "kvmdeck-x86_64-linux";

fn checksum(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// The newest build this copy should follow: where to get it and the checksum the release page states.
/// A test build follows the newest of anything. A released build follows released builds only.
fn newest(releases: &serde_json::Value, follows_test_builds: bool) -> Option<(String, String)> {
    releases.as_array()?.iter().filter(|release| follows_test_builds || release["prerelease"] != true).find_map(|release| {
        let build = release["assets"].as_array()?.iter().find(|asset| asset["name"] == BUILD)?;
        let stated = build["digest"].as_str()?.strip_prefix("sha256:")?;
        Some((build["browser_download_url"].as_str()?.to_string(), stated.to_string()))
    })
}

pub fn run() -> Result<(), String> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Err("ready-made builds exist for Linux on x86-64 only. Build this one from its source to update it".into());
    }
    // (Tests point this at a stand-in for the release page.)
    let from = std::env::var("KVMDECK_UPDATE_FROM").unwrap_or_else(|_| RELEASES.to_string());
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout_read(Duration::from_secs(30)).user_agent("kvmdeck-update").build();
    let page = agent
        .get(&from)
        .call()
        .map_err(|e| format!("cannot reach the release page: {e}"))?
        .into_string()
        .map_err(|e| format!("cannot read the release page: {e}"))?;
    let releases: serde_json::Value = serde_json::from_str(&page).map_err(|_| "the release page did not answer in the form expected")?;
    let (url, stated) =
        newest(&releases, env!("CARGO_PKG_VERSION").contains('-')).ok_or("the release page lists no build with a checksum for this kind of computer")?;

    let me = std::env::current_exe().map_err(|e| format!("cannot tell where this program is: {e}"))?;
    let mine = std::fs::read(&me).map_err(|e| format!("cannot read {}: {e}", me.display()))?;
    if checksum(&mine) == stated {
        println!("already the newest build");
        return Ok(());
    }

    let mut build = Vec::new();
    agent
        .get(&url)
        .call()
        .map_err(|e| format!("cannot fetch the new build: {e}"))?
        .into_reader()
        .take(256 << 20)
        .read_to_end(&mut build)
        .map_err(|e| format!("the new build did not arrive whole: {e}"))?;
    if checksum(&build) != stated {
        return Err("the build that arrived does not match the checksum the release page states. Nothing was changed".into());
    }

    // Put it beside this one first, and see that it runs, before anything is replaced.
    let new = me.with_extension("new");
    std::fs::write(&new, &build)
        .and_then(|()| std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)))
        .map_err(|e| format!("cannot write {}: {e}", new.display()))?;
    let tried = std::process::Command::new(&new).arg("--version").output();
    let says = match tried {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        _ => {
            std::fs::remove_file(&new).ok();
            return Err("the new build does not run on this computer. Nothing was changed".into());
        }
    };
    let previous = me.with_extension("previous");
    std::fs::copy(&me, &previous).map_err(|e| format!("cannot keep the build in place as {}: {e}", previous.display()))?;
    std::fs::rename(&new, &me).map_err(|e| format!("cannot put the new build in place: {e}"))?;
    println!("updated to {says}");
    println!("the build that was in place is kept as {}", previous.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> serde_json::Value {
        serde_json::json!([
            { "tag_name": "v0.2.0-dev", "prerelease": true, "assets": [
                { "name": "kvmdeck-x86_64-linux-abc1234", "browser_download_url": "https://x/named", "digest": "sha256:aa" },
                { "name": "kvmdeck-x86_64-linux", "browser_download_url": "https://x/test-build", "digest": "sha256:bb" } ] },
            { "tag_name": "v0.1.0", "prerelease": false, "assets": [
                { "name": "kvmdeck-x86_64-linux", "browser_download_url": "https://x/released", "digest": "sha256:cc" } ] }
        ])
    }

    #[test]
    fn a_test_build_follows_the_newest_build_of_any_kind() {
        assert_eq!(newest(&page(), true), Some(("https://x/test-build".into(), "bb".into())));
    }

    #[test]
    fn a_released_build_follows_released_builds_only() {
        assert_eq!(newest(&page(), false), Some(("https://x/released".into(), "cc".into())));
    }

    #[test]
    fn a_build_with_no_stated_checksum_is_never_taken() {
        let page = serde_json::json!([{ "prerelease": false, "assets": [{ "name": "kvmdeck-x86_64-linux", "browser_download_url": "https://x/blind" }] }]);
        assert_eq!(newest(&page, true), None);
        assert_eq!(newest(&serde_json::json!({"message": "rate limited"}), true), None);
    }
}
