//! Whether a newer version is out. Nothing here runs unless the person turned the notice on.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

pub const PROJECT: &str = "https://github.com/pedronalis/quack-fm";

/// Always the latest one: it answers with the address of its tag.
pub const PAGE: &str = "https://github.com/pedronalis/quack-fm/releases/latest";

const ONCE_IN: Duration = Duration::from_secs(24 * 3600);

/// How often an open app comes back to [`newer`], which is also how soon a failed try is repeated.
pub const LOOK_IN: Duration = Duration::from_secs(3600);

/// The version out there, when it is newer than `current`. The answer is kept in `kept`,
/// so the network is asked once a day however many times the app opens; without an answer,
/// what is kept still counts.
pub fn newer(kept: &Path, current: &str, ask: impl FnOnce() -> Option<String>) -> Option<String> {
    let asked = kept.metadata().and_then(|meta| meta.modified()).ok();
    // A date in the future has no age, and is asked again.
    let recent = asked.and_then(|at| at.elapsed().ok()).is_some_and(|age| age < ONCE_IN);
    let before = std::fs::read_to_string(kept).ok();
    let latest = match before {
        Some(latest) if recent => latest,
        before => match ask() {
            Some(latest) => {
                let _ = kept.parent().map(std::fs::create_dir_all);
                // Not kept, it is only asked again the next time.
                let _ = std::fs::write(kept, &latest);
                latest
            }
            None => before?,
        },
    };
    (numbers(&latest)? > numbers(current)?).then_some(latest)
}

/// Asks GitHub, with the `curl` of the system. Blocks: for a worker.
pub fn ask() -> Option<String> {
    let mut curl = Command::new("curl");
    curl.args(["--silent", "--max-time", "20", "--proto", "=https", "--output", "/dev/null"])
        .args(["--write-out", "%{redirect_url}", PAGE])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    crate::procutil::die_with_parent(&mut curl);
    tagged(&String::from_utf8(curl.output().ok()?.stdout).ok()?)
}

fn tagged(address: &str) -> Option<String> {
    let version = address.rsplit_once("/releases/tag/v")?.1;
    numbers(version).map(|_| version.into())
}

/// Three plain numbers: anything else (a test version, an error page) is no version.
fn numbers(version: &str) -> Option<[u32; 3]> {
    let parts: Result<Vec<_>, _> = version.split('.').map(str::parse).collect();
    parts.ok()?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn the_network_is_asked_once_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("quack/release");
        let out = |version: &str| Some(version.to_string());
        let nobody = || panic!("asked again");

        assert_eq!(newer(&kept, "0.1.1", || None), None, "offline");
        assert_eq!(newer(&kept, "0.1.1", || out("0.2.0")), out("0.2.0"));
        assert_eq!(newer(&kept, "0.1.1", nobody), out("0.2.0"));
        assert_eq!(newer(&kept, "0.2.0", nobody), None, "after updating");

        let set = |at| std::fs::File::options().write(true).open(&kept).unwrap().set_modified(at).unwrap();
        set(SystemTime::now() - ONCE_IN);
        assert_eq!(newer(&kept, "0.1.1", || None), out("0.2.0"), "offline a day later");
        assert_eq!(newer(&kept, "0.2.0", || out("0.10.0")), out("0.10.0"), "numbers, not letters");
        set(SystemTime::now() + ONCE_IN);
        assert_eq!(newer(&kept, "0.10.0", || out("0.9.9")), None);
    }

    #[test]
    fn only_a_plain_version_counts() {
        let page = "https://github.com/pedronalis/quack-fm/releases";
        assert_eq!(tagged(&format!("{page}/tag/v0.1.1")).as_deref(), Some("0.1.1"));
        for address in ["", page, &format!("{page}/tag/v0.2.0-rc1"), &format!("{page}/tag/v1.2.3.4"), &format!("{page}/tag/v1.2/../3")] {
            assert_eq!(tagged(address), None, "{address}");
        }
    }
}
