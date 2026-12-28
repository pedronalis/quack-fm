//! Best-effort Hyprland focus (the window comes to the current workspace),
//! isolated from both UI and D-Bus dispatch.

use std::process::{Command, Stdio};
use std::sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

pub struct Focuser {
    requests: Option<mpsc::SyncSender<()>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Focuser {
    pub fn spawn() -> std::io::Result<Self> {
        let (requests, rx) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let worker = thread::Builder::new().name("qk-focus".into()).spawn(move || {
            while let Ok(()) = rx.recv() {
                if stopping.load(Ordering::Relaxed) {
                    break;
                }
                let mut command = Command::new("hyprctl");
                command.args(focus_args());
                let _ = run_child(&mut command, &stopping, Duration::from_secs(2));
            }
        })?;
        Ok(Self { requests: Some(requests), stop, worker: Some(worker) })
    }

    pub fn request(&self) {
        if let Some(requests) = &self.requests {
            let _ = requests.try_send(());
        }
    }
}

impl Drop for Focuser {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.requests.take();
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

/// Brings the window to the workspace in front of the user, then focuses it:
/// `+0` is the active workspace, wherever the window was. Matched by class,
/// which only the single main window has (the picker is `quack-picker`):
/// a pid differs between a pid namespace and the compositor. Hyprland 0.56
/// reads a dispatch as Lua (`hl.dsp.*`) under a Lua config and as the old
/// text under a classic one; each form fails harmlessly under the other, so
/// both are sent.
fn focus_args() -> [String; 2] {
    const WINDOW: &str = "class:^(quack)$";
    ["--batch".into(), format!(
        "dispatch hl.dsp.window.move({{ workspace = \"+0\", follow = false, window = \"{WINDOW}\" }}) ; \
         dispatch hl.dsp.focus({{ window = \"{WINDOW}\" }}) ; \
         dispatch movetoworkspacesilent +0,{WINDOW} ; dispatch focuswindow {WINDOW}"
    )]
}

fn run_child(command: &mut Command, stop: &AtomicBool, timeout: Duration) -> Option<u32> {
    // No shell, no inherited input, and no child left behind at shutdown.
    let Ok(mut child) = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return None };
    let pid = child.id();
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Some(pid),
            Ok(None) if !stop.load(Ordering::Relaxed) && Instant::now() < deadline =>
                thread::sleep(Duration::from_millis(20)),
            _ => { let _ = child.kill(); let _ = child.wait(); return Some(pid); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_targets_only_the_main_window_without_shell_syntax() {
        assert_eq!(focus_args(), [
            "--batch",
            "dispatch hl.dsp.window.move({ workspace = \"+0\", follow = false, window = \"class:^(quack)$\" }) ; \
             dispatch hl.dsp.focus({ window = \"class:^(quack)$\" }) ; \
             dispatch movetoworkspacesilent +0,class:^(quack)$ ; dispatch focuswindow class:^(quack)$",
        ]);
    }

    #[test]
    fn stuck_owned_child_is_killed_and_reaped_on_timeout_or_shutdown() {
        // Tests never run hyprctl, even when the host happens to be Hyprland.
        for stopped in [false, true] {
            let mut command = Command::new("sleep");
            command.arg("30");
            let start = Instant::now();
            let pid = run_child(&mut command, &AtomicBool::new(stopped), Duration::from_millis(40)).unwrap();
            assert!(!std::path::Path::new("/proc").join(pid.to_string()).exists(), "Child must be reaped");
            assert!(start.elapsed() < Duration::from_secs(1));
        }
    }
}
