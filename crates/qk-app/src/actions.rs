//! The quick actions' own queue, one at a time and beside the serial
//! operations thread: an hour of video never holds up a paste or an undo.
//! What an action did reaches the undo journal through that thread, before
//! the UI hears it finished, so a Ctrl+Z right after it finds it.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use qk_core::actions::Tools;
use qk_core::{OpRequest, TrashDirs};

use crate::service::{ServiceEvent, TaskRequest, SizeInvalidator};

/// Progress reaches the UI at most this often (each new item and the end always do).
const PROGRESS_EVERY: Duration = Duration::from_millis(40);

/// Runs each queued action. `tools` finds the programs (asked per action:
/// one installed meanwhile is found); `clipboard` puts read text on the
/// clipboard, saying whether it could; results undo into `trash`.
#[allow(clippy::too_many_arguments)]
pub fn run(
    requests: Receiver<TaskRequest>,
    tasks: Sender<TaskRequest>,
    events: Sender<ServiceEvent>,
    ctx: egui::Context,
    tools: impl Fn() -> Tools,
    clipboard: impl Fn(&str) -> bool,
    trash: TrashDirs,
    sizes: SizeInvalidator,
) {
    for request in requests {
        let TaskRequest::Op { id, request, policy, cancel, .. } = request else { continue };
        let OpRequest::Action { action, inputs } = &request else { continue };
        let _ = events.send(ServiceEvent::OpStarted(id));
        ctx.request_repaint();
        let mut sent: Option<(Instant, usize)> = None;
        let mut result = qk_core::actions::execute_observed(
            action,
            inputs,
            policy,
            &tools(),
            &trash,
            &|| cancel.load(Ordering::Relaxed),
            &mut |progress| {
                let due = sent.is_none_or(|(at, item)| {
                    item != progress.item || at.elapsed() >= PROGRESS_EVERY || progress.bytes_done >= progress.bytes_total
                });
                if due {
                    sent = Some((Instant::now(), progress.item));
                    let _ = events.send(ServiceEvent::OpProgress(id, progress));
                    ctx.request_repaint();
                }
            },
            &mut |inputs, undo, rescan| {
                sizes.job(inputs, undo, rescan, &trash);
            },
        );
        let finished = Instant::now();
        if let Some(text) = result.as_mut().ok().and_then(|outcome| outcome.text.take()) {
            let written = clipboard(&text);
            let _ = events.send(ServiceEvent::CopyText { text, written });
        }
        if let Ok(outcome) = &result {
            if !outcome.undo.is_empty() {
                let label = trf!("{} {} item(s)", "{} {} item(ns)", action.verb().to_lowercase(), outcome.completed);
                let _ = tasks.send(TaskRequest::Journal { label, actions: outcome.undo.clone(), finished, request: request.clone() });
            }
        }
        if events.send(ServiceEvent::OpFinished { id, request, result }).is_err() {
            break;
        }
        ctx.request_repaint();
    }
}

/// Custom commands have unknown outputs: discard every known absolute tree,
/// then the same three readers service the current windows' subscriptions.
pub(crate) fn run_custom(
    runs: &[Vec<std::ffi::OsString>],
    dir: &std::path::Path,
    cancelled: &dyn Fn() -> bool,
    sizes: &SizeInvalidator,
) -> Result<(), String> {
    struct Receipt<'a>(&'a SizeInvalidator);
    impl Drop for Receipt<'_> {
        fn drop(&mut self) { self.0.rescan(vec![std::path::PathBuf::from("/")]); }
    }
    let _receipt = Receipt(sizes);
    for argv in runs {
        if cancelled() { return Err(tr!("Operation canceled", "Operação cancelada").into()); }
        let step = qk_core::actions::Step { argv: argv.clone(), meter: qk_core::actions::Meter::Whole };
        qk_core::actions::run_step(&step, dir, cancelled, &mut |_| {}).map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::AtomicBool;
    use std::sync::{mpsc, Arc};

    use qk_core::actions::{Action, Format};
    use qk_core::ConflictPolicy;

    use super::*;
    use crate::journal::Journal;

    fn picture(path: &Path) {
        let mut bytes = b"P6\n8 8\n255\n".to_vec();
        bytes.extend((0..64).flat_map(|i| [i as u8 * 4, 255 - i as u8 * 4, 90]));
        std::fs::write(path, bytes).unwrap();
    }

    /// Waits for the first event `pick` takes, failing after a while.
    fn wait<T>(events: &mpsc::Receiver<ServiceEvent>, mut pick: impl FnMut(ServiceEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let event = events.recv_timeout(left).expect("the expected event never came");
            if let Some(found) = pick(event) {
                return found;
            }
        }
    }

    #[test]
    fn ctrl_z_after_an_action_sends_its_results_to_the_trash_and_redoes() {
        let tools = Tools::system();
        if !tools.magick.is_file() {
            eprintln!("no magick: test skipped");
            return;
        }
        let root = tempfile::Builder::new().prefix("quack-acoes-undo-").tempdir().unwrap();
        let dir = root.path().join("fotos");
        std::fs::create_dir_all(&dir).unwrap();
        let inputs = vec![dir.join("a.ppm"), dir.join("b.ppm")];
        inputs.iter().for_each(|input| picture(input));
        let journal_path = root.path().join("journal.jsonl");
        let trash = TrashDirs::at(root.path().join("Trash"));

        let (task_tx, task_rx) = mpsc::channel();
        let (action_tx, action_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let serial = {
            let (events, journal, trash) = (event_tx.clone(), Journal::at(journal_path.clone()), trash.clone());
            std::thread::spawn(move || crate::service::run_tasks(task_rx, events, egui::Context::default(), journal, trash, SizeInvalidator::disconnected()))
        };
        let actions = {
            let (tasks, trash) = (task_tx.clone(), trash.clone());
            std::thread::spawn(move || run(action_rx, tasks, event_tx, egui::Context::default(), Tools::system, |_: &str| false, trash, SizeInvalidator::disconnected()))
        };

        let request = OpRequest::Action { action: Action::To(Format::Webp), inputs: inputs.clone() };
        let cancel = Arc::new(AtomicBool::new(false));
        let verify = Arc::new(AtomicBool::new(false));
        action_tx.send(TaskRequest::Op { id: 7, request, policy: ConflictPolicy::Ask, verify, cancel }).unwrap();
        let outcome = wait(&events, |event| match event {
            ServiceEvent::OpFinished { id: 7, result, .. } => Some(result.expect("the conversion failed")),
            _ => None,
        });
        assert_eq!(outcome.completed, 2, "{:?}", outcome.failed);
        let results = [dir.join("a.webp"), dir.join("b.webp")];
        assert!(results.iter().all(|result| result.is_file()));

        // The toast's Undo: the next request on the serial thread.
        task_tx.send(TaskRequest::Undo).unwrap();
        let redo = wait(&events, |event| match event {
            ServiceEvent::Redoable(request) => Some(request),
            _ => None,
        });
        let undone = wait(&events, |event| match event {
            ServiceEvent::Undone(result) => Some(result),
            _ => None,
        });
        assert_eq!(undone, Ok(0));
        assert!(results.iter().all(|result| !result.exists()));
        assert!(inputs.iter().all(|input| input.is_file()));
        assert!(trash.files.join("a.webp").is_file() && trash.files.join("b.webp").is_file());

        let request = redo.expect("the quick action must be offered for redo");
        assert!(matches!(&request, OpRequest::Action { action: Action::To(Format::Webp), inputs: paths } if paths == &inputs));
        action_tx.send(TaskRequest::Op {
            id: 8, request, policy: ConflictPolicy::Ask,
            verify: Arc::new(AtomicBool::new(false)), cancel: Arc::new(AtomicBool::new(false)),
        }).unwrap();
        let outcome = wait(&events, |event| match event {
            ServiceEvent::OpFinished { id: 8, result, .. } => Some(result.expect("redo conversion failed")),
            _ => None,
        });
        assert_eq!(outcome.completed, 2, "{:?}", outcome.failed);
        assert!(results.iter().all(|result| result.is_file()));
        task_tx.send(TaskRequest::Undo).unwrap();
        let again = wait(&events, |event| match event {
            ServiceEvent::Redoable(request) => Some(request),
            _ => None,
        });
        assert!(again.is_some(), "the redone action must remain redoable after its own undo");
        let undone = wait(&events, |event| match event {
            ServiceEvent::Undone(result) => Some(result),
            _ => None,
        });
        assert_eq!(undone, Ok(0));
        assert!(results.iter().all(|result| !result.exists()));
        assert!(inputs.iter().all(|input| input.is_file()));

        drop((task_tx, action_tx));
        actions.join().unwrap();
        serial.join().unwrap();
        assert_eq!(Journal::at(journal_path).len(), 0);
    }

    #[test]
    fn ctrl_z_after_an_in_place_action_brings_the_original_back_byte_for_byte() {
        let tools = Tools::system();
        if !tools.magick.is_file() || !tools.oxipng.is_file() {
            eprintln!("no magick/oxipng: test skipped");
            return;
        }
        let root = tempfile::Builder::new().prefix("quack-acoes-undo-").tempdir().unwrap();
        let dir = root.path().join("fotos");
        std::fs::create_dir_all(&dir).unwrap();
        let ppm = dir.join("tela.ppm");
        picture(&ppm);
        let png = dir.join("tela.png");
        // A PNG written without care, so there is something to optimize.
        let made = std::process::Command::new(&tools.magick)
            .arg(&ppm)
            .args(["-define", "png:compression-level=0"])
            .arg(&png)
            .status()
            .unwrap();
        assert!(made.success());
        std::fs::remove_file(&ppm).unwrap();
        let original = std::fs::read(&png).unwrap();
        let journal_path = root.path().join("journal.jsonl");
        let trash = TrashDirs::at(root.path().join("Trash"));

        let (task_tx, task_rx) = mpsc::channel();
        let (action_tx, action_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let serial = {
            let (events, journal, trash) = (event_tx.clone(), Journal::at(journal_path.clone()), trash.clone());
            std::thread::spawn(move || crate::service::run_tasks(task_rx, events, egui::Context::default(), journal, trash, SizeInvalidator::disconnected()))
        };
        let actions = {
            let (tasks, trash) = (task_tx.clone(), trash.clone());
            std::thread::spawn(move || run(action_rx, tasks, event_tx, egui::Context::default(), Tools::system, |_: &str| false, trash, SizeInvalidator::disconnected()))
        };

        let request = OpRequest::Action { action: Action::OptimizeLossless, inputs: vec![png.clone()] };
        let (cancel, verify) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        action_tx.send(TaskRequest::Op { id: 9, request, policy: ConflictPolicy::Ask, verify, cancel }).unwrap();
        let outcome = wait(&events, |event| match event {
            ServiceEvent::OpFinished { id: 9, result, .. } => Some(result.expect("the optimization failed")),
            _ => None,
        });
        assert_eq!(outcome.completed, 1, "{:?}", outcome.failed);
        let optimized = std::fs::read(&png).unwrap();
        assert!(optimized.len() < original.len(), "{} >= {}", optimized.len(), original.len());
        assert_eq!(std::fs::read(trash.files.join("tela.png")).unwrap(), original, "the original waits in the trash");

        task_tx.send(TaskRequest::Undo).unwrap();
        let undone = wait(&events, |event| match event {
            ServiceEvent::Undone(result) => Some(result),
            _ => None,
        });
        assert_eq!(undone, Ok(0));
        assert_eq!(std::fs::read(&png).unwrap(), original, "Ctrl+Z gives the original back byte for byte");
        let listing: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(listing, ["tela.png"]);
        let trashed: Vec<Vec<u8>> =
            std::fs::read_dir(&trash.files).unwrap().map(|e| std::fs::read(e.unwrap().path()).unwrap()).collect();
        assert_eq!(trashed, [optimized], "the optimized file goes to the trash");

        drop((task_tx, action_tx));
        actions.join().unwrap();
        serial.join().unwrap();
    }

    #[test]
    fn copied_text_reaches_the_ui_before_the_end_and_only_once() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::Builder::new().prefix("quack-acoes-texto-").tempdir().unwrap();
        let tesseract = root.path().join("tesseract");
        std::fs::write(&tesseract, "#!/bin/sh\nprintf 'Nota fiscal\\nTotal: R$ 10\\n' > \"$2.txt\"\n").unwrap();
        std::fs::set_permissions(&tesseract, std::fs::Permissions::from_mode(0o755)).unwrap();
        let nota = root.path().join("nota.png");
        std::fs::write(&nota, b"png").unwrap();

        let (task_tx, _tasks) = mpsc::channel();
        let (action_tx, action_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let trash = TrashDirs::at(root.path().join("Trash"));
        let tools = move || Tools { tesseract: tesseract.clone(), ..Tools::system() };
        // Never the real clipboard: the worker's writer is a stand-in.
        let board = Arc::new(std::sync::Mutex::new(Vec::new()));
        let clipboard = {
            let board = board.clone();
            move |text: &str| {
                board.lock().unwrap().push(text.to_string());
                true
            }
        };
        let actions =
            std::thread::spawn(move || run(action_rx, task_tx, event_tx, egui::Context::default(), tools, clipboard, trash, SizeInvalidator::disconnected()));
        let request = OpRequest::Action { action: Action::CopyText, inputs: vec![nota] };
        let (cancel, verify) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        action_tx.send(TaskRequest::Op { id: 3, request, policy: ConflictPolicy::Ask, verify, cancel }).unwrap();
        let copied = wait(&events, |event| match event {
            ServiceEvent::CopyText { text, written } => Some((text, written)),
            ServiceEvent::OpFinished { .. } => panic!("the end came before the text"),
            _ => None,
        });
        assert_eq!(copied, ("Nota fiscal\nTotal: R$ 10".to_string(), true));
        assert_eq!(*board.lock().unwrap(), ["Nota fiscal\nTotal: R$ 10"]);
        let outcome = wait(&events, |event| match event {
            ServiceEvent::OpFinished { id: 3, result, .. } => Some(result.expect("the reading failed")),
            _ => None,
        });
        assert_eq!((outcome.completed, outcome.text), (1, None));
        drop(action_tx);
        actions.join().unwrap();
    }
}
