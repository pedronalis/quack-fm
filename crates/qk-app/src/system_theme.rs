//! The desktop's light or dark preference, from the XDG settings portal.
//! winit reports no theme on Wayland, so "System" asks the portal itself,
//! through `busctl`, instead of linking a D-Bus library.

use std::io::BufRead;
use std::process::{Command, Stdio};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const MATCH: &str = "type='signal',interface='org.freedesktop.portal.Settings',member='SettingChanged'";

/// `color-scheme` as the portal numbers it: 1 dark, 2 light, else no preference.
fn scheme(value: u64) -> Option<bool> {
    match value {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// `busctl call` prints the variant as `v u 1`.
fn parse_read(out: &str) -> Option<bool> {
    let mut words = out.split_whitespace();
    (words.next() == Some("v") && words.next() == Some("u")).then_some(())?;
    scheme(words.next()?.parse().ok()?)
}

/// One `busctl --json=short monitor` line; `None` when it is another setting.
fn parse_signal(line: &str) -> Option<Option<bool>> {
    let message: serde_json::Value = serde_json::from_str(line).ok()?;
    let data = message.get("payload")?.get("data")?.as_array()?;
    if data.first()?.as_str()? != "org.freedesktop.appearance" || data.get(1)?.as_str()? != "color-scheme" {
        return None;
    }
    Some(scheme(data.get(2)?.get("data")?.as_u64()?))
}

/// The preference now; `None` when there is none or no portal answers within
/// `wait` (a systemd time span, `300ms`). Blocks on a process: never on the UI thread.
pub fn read(wait: &str) -> Option<bool> {
    let out = Command::new("busctl")
        .args(["--user", &format!("--timeout={wait}"), "call", DEST, PATH, "org.freedesktop.portal.Settings", "ReadOne", "ss"])
        .args(["org.freedesktop.appearance", "color-scheme"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    parse_read(&String::from_utf8_lossy(&out.stdout))
}

/// Sends the preference now and at every change, on its own thread, until
/// `send` returns false. The listener dies with Quack.
pub fn spawn(mut send: impl FnMut(Option<bool>) -> bool + Send + 'static) {
    let _ = std::thread::Builder::new().name("quack-theme".into()).spawn(move || {
        // Listen before reading, so a change between the two is not lost.
        let mut command = Command::new("busctl");
        command
            .args(["--user", "--json=short", "monitor", "--match", MATCH])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        qk_core::procutil::die_with_parent(&mut command);
        let mut child = command.spawn().ok();
        // A portal still starting at login may take a while to answer.
        if !send(read("2")) {
            child.iter_mut().for_each(|c| {
                let _ = c.kill();
                let _ = c.wait();
            });
            return;
        }
        let Some(mut child) = child else { return };
        let Some(out) = child.stdout.take() else { return };
        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if let Some(dark) = parse_signal(&line) {
                if !send(dark) {
                    break;
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_portal_answer() {
        assert_eq!(parse_read("v u 1\n"), Some(true));
        assert_eq!(parse_read("v u 2\n"), Some(false));
        assert_eq!(parse_read("v u 0\n"), None);
        assert_eq!(parse_read(""), None);
    }

    #[test]
    fn takes_only_color_scheme_changes() {
        let line = |ns: &str, key: &str, value: u32| {
            format!(
                r#"{{"type":"signal","member":"SettingChanged","payload":{{"type":"ssv","data":["{ns}","{key}",{{"type":"u","data":{value}}}]}}}}"#
            )
        };
        assert_eq!(parse_signal(&line("org.freedesktop.appearance", "color-scheme", 2)), Some(Some(false)));
        assert_eq!(parse_signal(&line("org.freedesktop.appearance", "color-scheme", 1)), Some(Some(true)));
        assert_eq!(parse_signal(&line("org.freedesktop.appearance", "color-scheme", 0)), Some(None));
        assert_eq!(parse_signal(&line("org.freedesktop.appearance", "accent-color", 1)), None);
        assert_eq!(parse_signal("not json"), None);
    }
}
