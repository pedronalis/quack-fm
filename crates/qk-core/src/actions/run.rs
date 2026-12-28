//! Runs one quick action. Each input (or all of a merge) is worked in a
//! hidden folder beside its results, which are published only once every
//! program succeeded: a failure or a cancel leaves nothing half-written.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use super::{
    count_done, explain, ffmpeg_out_time, folders, lower_ext, merged_output, missing_model, ocr_page, ocr_page_files,
    outputs, pages, pdf_text_pages, percent, refuse, srt, steps, transcreve_at, transcreve_files, transcreve_stem,
    transcreve_wait, video,
    Action, FileClass, Meter, Step, Tools, TEXT_FILE, TRANSCREVE_RUNNING,
};
use crate::ops::{Conflict, ConflictPolicy, OpFailure, OpOutcome, OpProgress, UndoAction};
use crate::trash::{self, TrashDirs};

/// One unit of work: one input and its results, or a merge.
struct Job {
    inputs: Vec<PathBuf>,
    outputs: Vec<PathBuf>,
    /// What the panel names while it runs.
    current: PathBuf,
    /// The result replaces the input (which goes to the trash).
    in_place: bool,
    /// What a replaced input keeps is only its tags: other notes (the
    /// address it was downloaded from) are metadata too.
    strips: bool,
    /// Input already matches the requested format (case-insensitive/synonym).
    same_format: bool,
}

fn jobs(action: &Action, inputs: &[PathBuf]) -> Vec<Job> {
    let (in_place, strips) = (action.in_place(), *action == Action::StripMetadata);
    if action.merges(inputs.len()) {
        return merged_output(action, inputs)
            .map(|out| Job { inputs: inputs.to_vec(), outputs: vec![out.clone()], current: out, in_place, strips, same_format: false })
            .into_iter()
            .collect();
    }
    inputs
        .iter()
        .map(|input| {
            let same_format = matches!(action, Action::To(fmt) if fmt.is(&lower_ext(input)));
            Job { inputs: vec![input.clone()], outputs: outputs(action, input), current: input.clone(), in_place, strips, same_format }
        })
        .collect()
}

impl Job {
    /// The input is already what the action makes ("b.jpg" or "IMG_001.JPG" to JPEG,
    /// in a selection that mixes formats): nothing to do, and never replaced.
    fn already(&self) -> bool {
        !self.in_place && (self.same_format || self.outputs.iter().any(|out| self.inputs.contains(out)))
    }

    /// Results that would land on something already there; an in-place
    /// result replaces its own input and is never one.
    fn taken(&self) -> impl Iterator<Item = &PathBuf> {
        self.outputs.iter().filter(|out| !self.inputs.contains(out) && out.symlink_metadata().is_ok())
    }

    /// Where the job works: beside its results, or in the temporary folder
    /// when it makes none (reading text works in a folder it cannot write).
    fn stage_dir(&self) -> PathBuf {
        match self.outputs.first() {
            Some(out) => out.parent().map(Path::to_path_buf).unwrap_or_default(),
            None => std::env::temp_dir(),
        }
    }
}

/// What `Ask` reports: each result that already exists, against its input.
pub fn conflicts(action: &Action, inputs: &[PathBuf]) -> Vec<Conflict> {
    jobs(action, inputs)
        .iter()
        .filter(|job| !job.already())
        .flat_map(|job| job.taken().map(|out| Conflict::between(&job.inputs[0], out)).collect::<Vec<_>>())
        .collect()
}

/// A result this same run published a moment ago.
fn made_here(undo: &[UndoAction], path: &Path) -> bool {
    undo.iter().any(|done| matches!(done, UndoAction::TrashCreated(made) if made == path))
}

/// Runs `action` on `inputs`. Results that exist follow `policy`: `Ask`
/// reports them and touches nothing, `KeepBoth` takes a free name,
/// `Replace` sends the old one to the trash in `dirs`, `Skip` leaves the
/// input alone. Each result is undone by trashing it.
pub fn execute(
    action: &Action,
    inputs: &[PathBuf],
    policy: ConflictPolicy,
    tools: &Tools,
    dirs: &TrashDirs,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> Result<OpOutcome, OpFailure> {
    execute_observed(action, inputs, policy, tools, dirs, cancelled, progress, &mut |_, _, _| {})
}

type ChangeObserver<'a> = dyn FnMut(&[PathBuf], &[UndoAction], &[PathBuf]) + 'a;

/// Reports each job AFTER publishing, rollback and stage cleanup, even when a
/// later job fails or is cancelled. Undo receipts carry the actual unique names;
/// the third argument names subtrees whose unknown descendants must be rescanned.
#[allow(clippy::too_many_arguments)]
pub fn execute_observed(
    action: &Action,
    inputs: &[PathBuf],
    policy: ConflictPolicy,
    tools: &Tools,
    dirs: &TrashDirs,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
    changed: &mut ChangeObserver<'_>,
) -> Result<OpOutcome, OpFailure> {
    let jobs = jobs(action, inputs);
    if jobs.is_empty() {
        return Err(OpFailure::Failed(tr!("Nothing to do", "Nada para fazer").into()));
    }
    // Said before any question about results that exist.
    if let Some(why) = jobs.iter().map(|job| refuse(action, &job.inputs[0])).collect::<Option<Vec<_>>>() {
        return Err(OpFailure::Failed(why.into_iter().next().unwrap_or_default()));
    }
    if jobs.iter().all(|job| steps(action, &job.inputs, &job.outputs, tools).is_empty()) {
        return Err(OpFailure::Failed(tr!("Not available yet", "Ainda não disponível").into()));
    }
    // Also before any question: nothing could come of answering it.
    let lacking: Vec<Option<String>> = jobs.iter().map(|job| lacks(action, &job.inputs, &job.outputs, tools)).collect();
    if let Some(Some(why)) = lacking.first().filter(|_| lacking.iter().all(Option::is_some)) {
        return Err(OpFailure::Failed(why.clone()));
    }
    if policy == ConflictPolicy::Ask {
        let found = conflicts(action, inputs);
        if !found.is_empty() {
            return Err(OpFailure::NeedsDecision(found));
        }
    }
    let mut swept: Vec<PathBuf> = Vec::new();
    for dir in jobs.iter().map(Job::stage_dir) {
        if !swept.contains(&dir) {
            sweep(&dir, STAGE_PREFIX, STAGE_GRACE);
            changed(std::slice::from_ref(&dir), &[], &[]);
            swept.push(dir);
        }
    }
    let mut outcome = OpOutcome::default();
    let mut texts: Vec<String> = Vec::new();
    let items = jobs.len();
    for (item, job) in jobs.iter().enumerate() {
        if cancelled() {
            outcome.cancelled = true;
            break;
        }
        // What this run made itself is no reason to skip: it gets a free name.
        let skip = policy == ConflictPolicy::Skip && job.taken().any(|out| !made_here(&outcome.undo, out));
        if job.already() || skip {
            outcome.skipped += 1;
            continue;
        }
        let mut report = |bytes_done: u64, bytes_total: u64| {
            progress(OpProgress { item, items, current: job.current.clone(), bytes_done, bytes_total })
        };
        report(0, 1);
        let before = outcome.undo.len();
        let result = run_job(action, job, policy, tools, dirs, cancelled, &mut report, &mut outcome.undo);
        let mut touched = job.inputs.clone();
        touched.push(job.stage_dir());
        // Includes failed/cancelled blocks, forgotten-cache sweep and the
        // successful Blocks::finish. A known hash can change below an unchanged
        // blocks-root stamp, so a single changed path is insufficient.
        let rescan: &[PathBuf] = if video::upscales_video(action, &job.inputs[0]) {
            std::slice::from_ref(&tools.blocks)
        } else { &[] };
        changed(&touched, &outcome.undo[before..], rescan);
        match result {
            Ok(text) => {
                outcome.completed += 1;
                texts.extend(text);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                outcome.cancelled = true;
                break;
            }
            Err(err) => outcome.failed.push((job.current.clone(), err.to_string())),
        }
    }
    // A cancel copies nothing: half of what was asked would pass for all of it.
    if !texts.is_empty() && !outcome.cancelled {
        outcome.text = Some(texts.join("\n\n"));
    }
    Ok(outcome)
}

/// Each step's progress counts as this many units of the job's.
const STEP_UNITS: u64 = 10_000;

/// The hidden working folders, beside the results.
const STAGE_PREFIX: &str = ".quack-acao-";
/// Held (flock) by the run working in a folder; a folder nobody holds was
/// left by a Quack that died.
const STAGE_LOCK: &str = ".trava";
/// A working folder this young may still be getting its lock.
const STAGE_GRACE: Duration = Duration::from_secs(60);

/// A working folder in `dir`, locked while its run lives.
pub(super) fn stage_in(dir: &Path) -> io::Result<(tempfile::TempDir, fs::File)> {
    let stage = tempfile::Builder::new().prefix(STAGE_PREFIX).tempdir_in(dir)?;
    let lock = lock_in(stage.path())?;
    Ok((stage, lock))
}

/// Locks the folder `dir` for as long as the file given lives; fails when
/// someone else holds it.
pub(super) fn lock_in(dir: &Path) -> io::Result<fs::File> {
    let lock = fs::File::create(dir.join(STAGE_LOCK))?;
    // SAFETY: flock on a file this process just opened.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(lock)
}

/// Removes the folders in `dir` named `prefix…` that nobody locks (see
/// [`lock_in`]) and nothing touched in `older` than this: working folders
/// a Quack killed outright left, or a video's blocks long forgotten.
pub(super) fn sweep(dir: &Path, prefix: &str, older: Duration) {
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if !entry.file_name().as_encoded_bytes().starts_with(prefix.as_bytes()) {
            continue;
        }
        let Ok(meta) = entry.path().symlink_metadata() else { continue };
        let old = meta.modified().ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age > older);
        if !meta.is_dir() || !old {
            continue;
        }
        let lock = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(entry.path().join(STAGE_LOCK));
        let _held = match lock {
            // SAFETY: flock on a file this process just opened; kept alive during remove_dir_all.
            Ok(lock) => {
                // SAFETY: `lock` is a valid open file descriptor owned by this scope.
                if (unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }) != 0 {
                    continue;
                }
                Some(lock)
            }
            // No lock at all (killed before it took one): nobody holds it.
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(_) => continue,
        };
        // Never follows the input links inside: only the folder goes.
        let _ = fs::remove_dir_all(entry.path());
    }
}

/// Runs one job and publishes its results; "Copy text" gives what it read.
#[allow(clippy::too_many_arguments)]
fn run_job(
    action: &Action,
    job: &Job,
    policy: ConflictPolicy,
    tools: &Tools,
    dirs: &TrashDirs,
    cancelled: &dyn Fn() -> bool,
    report: &mut dyn FnMut(u64, u64),
    undo: &mut Vec<UndoAction>,
) -> io::Result<Option<String>> {
    if let Some(why) = job.inputs.first().and_then(|input| refuse(action, input)) {
        return Err(io::Error::other(why));
    }
    let (stage, _lock) = stage_in(&job.stage_dir())?;
    let cwd = stage.path();
    // The programs run in the working folder and read short relative names,
    // never a file's own nor its folder's: ImageMagick takes "%d" in a path
    // for a frame number, and a name can look like an option or a protocol.
    fs::create_dir(cwd.join(".entrada"))?;
    let staged_inputs: Vec<PathBuf> = job
        .inputs
        .iter()
        .enumerate()
        .map(|(index, input)| {
            let link = Path::new(".entrada").join(plain_name(index, input));
            // A disk without links (FAT) gets the absolute path itself:
            // starting with "/", it is never an option nor a protocol.
            if input.is_absolute() && std::os::unix::fs::symlink(input, cwd.join(&link)).is_ok() {
                link
            } else {
                input.clone()
            }
        })
        .collect();
    let staged_outputs: Vec<PathBuf> =
        job.outputs.iter().enumerate().map(|(index, out)| PathBuf::from(plain_name(index, out))).collect();

    let upscales_video = video::upscales_video(action, &job.inputs[0]);
    let mut steps = if *action == Action::Transcribe {
        // transcreve names its files after the file it reads: never a link's "0.mp4".
        let inputs: Vec<PathBuf> = job.inputs.iter().map(std::path::absolute).collect::<io::Result<_>>()?;
        steps(action, &inputs, &staged_outputs, tools)
    } else {
        steps(action, &staged_inputs, &staged_outputs, tools)
    };
    if steps.is_empty() {
        return Err(io::Error::other(tr!("Not available yet", "Ainda não disponível")));
    }
    if let Some(why) = lacks(action, &job.inputs, &job.outputs, tools) {
        return Err(io::Error::other(why));
    }
    for folder in folders(action, &staged_outputs) {
        fs::create_dir(cwd.join(folder))?;
    }
    // A video upscale measures itself, block by block.
    if !upscales_video {
        measure(action, &mut steps, &staged_inputs, cwd, tools, cancelled)?;
    }
    let mut text = None;
    let mut blocks = None;
    match action {
        Action::CopyText => text = Some(read_text(&steps, &staged_inputs[0], cwd, tools, cancelled, report)?),
        Action::Transcribe => transcribe(&steps[0], &staged_outputs, cwd, tools, cancelled, report)?,
        _ if upscales_video => {
            // The blocks' folder goes by the video's own path.
            let input = std::path::absolute(&job.inputs[0])?;
            let out = &staged_outputs[0];
            blocks = Some(video::upscale_video(&input, &staged_inputs[0], out, cwd, tools, cancelled, report)?);
        }
        _ => run_steps(&steps, cwd, cancelled, report)?,
    }
    let made: Vec<PathBuf> = staged_outputs.iter().map(|out| cwd.join(out)).collect();
    if made.iter().any(|out| out.symlink_metadata().is_err()) {
        return Err(io::Error::other(tr!("The program finished without producing the result", "O programa terminou sem gerar o resultado")));
    }
    if cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, tr!("Operation canceled", "Operação cancelada")));
    }
    for (staged, out) in made.iter().zip(&job.outputs) {
        publish(staged, out, job, policy, dirs, undo)?;
    }
    // Only now: had the result not reached its place, a new run would join the blocks again.
    if let Some(blocks) = blocks {
        blocks.finish();
    }
    Ok(text)
}

/// The program (or model) the steps on `inputs` need and this machine
/// lacks. None for an action not available yet: that is said apart.
fn lacks(action: &Action, inputs: &[PathBuf], outputs: &[PathBuf], tools: &Tools) -> Option<String> {
    let steps = steps(action, inputs, outputs, tools);
    if steps.is_empty() {
        return None;
    }
    lacking(&steps).or_else(|| missing_model(action, inputs.first()?, tools))
}

/// "X is not installed" for the first program `steps` need and this machine lacks.
fn lacking(steps: &[Step]) -> Option<String> {
    Tools::missing(steps).map(|program| trf!("{program} is not installed", "Falta o programa {program}"))
}

/// Runs `steps` in turn, each an equal share of the job's progress.
fn run_steps(steps: &[Step], cwd: &Path, cancelled: &dyn Fn() -> bool, report: &mut dyn FnMut(u64, u64)) -> io::Result<()> {
    let total = steps.len() as u64 * STEP_UNITS;
    for (index, step) in steps.iter().enumerate() {
        let base = index as u64 * STEP_UNITS;
        run_step(step, cwd, cancelled, &mut |line| {
            if let Some(fraction) = reading(&step.meter, line) {
                report(base + (fraction.clamp(0.0, 1.0) * STEP_UNITS as f64) as u64, total);
            }
        })?;
        report(base + STEP_UNITS, total);
    }
    Ok(())
}

/// Runs "Copy text" and gives what it read. The pages of a PDF that
/// have no text in them, when they are most of it (a scan), are then drawn
/// and read one at a time.
fn read_text(
    steps: &[Step],
    input: &Path,
    cwd: &Path,
    tools: &Tools,
    cancelled: &dyn Fn() -> bool,
    report: &mut dyn FnMut(u64, u64),
) -> io::Result<String> {
    let pdf = FileClass::of_path(input) == Some(FileClass::Pdf);
    if pdf {
        // Quick, and maybe only the start: the drawn pages are the progress.
        for step in steps {
            run_step(step, cwd, cancelled, &mut |_| {})?;
        }
    } else {
        run_steps(steps, cwd, cancelled, report)?;
    }
    let raw = String::from_utf8_lossy(&fs::read(cwd.join(TEXT_FILE))?).into_owned();
    let text = if pdf {
        let (mut pages, scanned) = pdf_text_pages(&raw);
        read_pages(input, &scanned, &mut pages, cwd, tools, cancelled, report)?;
        pages.into_iter().filter(|page| !page.is_empty()).collect::<Vec<_>>().join("\n\n")
    } else {
        super::clean_text(&raw)
    };
    report(STEP_UNITS, STEP_UNITS);
    if text.is_empty() {
        return Err(io::Error::other(tr!("No text found", "Nenhum texto encontrado")));
    }
    Ok(text)
}

/// Draws the pages `numbers` (1-based) of `input` and reads each into its
/// place in `pages`, deleting the picture as it goes.
fn read_pages(
    input: &Path,
    numbers: &[u64],
    pages: &mut [String],
    cwd: &Path,
    tools: &Tools,
    cancelled: &dyn Fn() -> bool,
    report: &mut dyn FnMut(u64, u64),
) -> io::Result<()> {
    let Some(&first) = numbers.first() else { return Ok(()) };
    if let Some(why) = lacking(&ocr_page(input, first, tools)) {
        return Err(io::Error::other(why));
    }
    let [text_file, picture] = ocr_page_files();
    for (done, &page) in numbers.iter().enumerate() {
        for step in ocr_page(input, page, tools) {
            run_step(&step, cwd, cancelled, &mut |_| {})?;
        }
        let text = fs::read(cwd.join(&text_file)).map(|bytes| super::clean_text(&String::from_utf8_lossy(&bytes)));
        let _ = fs::remove_file(cwd.join(&text_file));
        let _ = fs::remove_file(cwd.join(&picture));
        if let (Ok(text), Some(slot)) = (text, (page as usize).checked_sub(1).and_then(|i| pages.get_mut(i))) {
            *slot = text;
        }
        report((done as u64 + 1) * STEP_UNITS / numbers.len() as u64, STEP_UNITS);
    }
    Ok(())
}

/// Starts (or finds) the transcription with `start`, follows it to the end
/// and writes its running text and its subtitles to `out` (`x.txt`,
/// `x.srt`). A cancel stops a short one transcribed right here (the GPU was
/// free); one that went to systemd only stops being followed: it runs on,
/// and asking again later gives it at once.
fn transcribe(
    start: &Step,
    out: &[PathBuf],
    cwd: &Path,
    tools: &Tools,
    cancelled: &dyn Fn() -> bool,
    report: &mut dyn FnMut(u64, u64),
) -> io::Result<()> {
    let mut said = Vec::new();
    run_step(start, cwd, cancelled, &mut |line| said.push(line.to_string()))?;
    let Some(head) = said.iter().find(|line| transcreve_stem(line).is_some()) else {
        return Err(io::Error::other(format!("transcreve: {}", super::transcreve_failure(&said))));
    };
    if !head.starts_with("pronto: ") {
        let stem = transcreve_stem(head).unwrap_or_default().to_string();
        said = follow(&stem, cwd, tools, cancelled, report)?;
    }
    let Some((text, segments)) = said.iter().find_map(|line| transcreve_files(line)) else {
        return Err(io::Error::other(tr!("transcreve did not say where the text is", "transcreve não disse onde ficou o texto")));
    };
    let [text_out, subtitles_out] = out else { return Err(io::Error::other(tr!("Invalid path", "Caminho inválido"))) };
    fs::copy(&text, cwd.join(text_out))?;
    fs::write(cwd.join(subtitles_out), srt(&fs::read_to_string(&segments)?))?;
    report(STEP_UNITS, STEP_UNITS);
    Ok(())
}

/// Waits on the transcription `stem` until it is done, saying how far it
/// is; gives `transcreve`'s report, which lists its files.
fn follow(
    stem: &str,
    cwd: &Path,
    tools: &Tools,
    cancelled: &dyn Fn() -> bool,
    report: &mut dyn FnMut(u64, u64),
) -> io::Result<Vec<String>> {
    let step = transcreve_wait(stem, tools);
    loop {
        let mut said = Vec::new();
        let (status, _) = run_program(&step, cwd, cancelled, &mut |line| {
            if let Some(fraction) = reading(&step.meter, line) {
                report((fraction.clamp(0.0, 1.0) * STEP_UNITS as f64) as u64, STEP_UNITS);
            }
            said.push(line.to_string());
        })?;
        match status.code() {
            Some(0) => return Ok(said),
            Some(TRANSCREVE_RUNNING) => {}
            _ => return Err(io::Error::other(format!("transcreve: {}", super::transcreve_failure(&said)))),
        }
    }
}

/// Fills in what the meters need and the steps could not know: a video's
/// length, a PDF's pages. Also refuses pages past the end of the PDF.
fn measure(
    action: &Action,
    steps: &mut [Step],
    inputs: &[PathBuf],
    cwd: &Path,
    tools: &Tools,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<()> {
    let Some(input) = inputs.first() else { return Ok(()) };
    if steps.iter().any(|step| step.meter == Meter::Ffmpeg { total_us: 0 }) {
        let args: [&dyn AsRef<OsStr>; 7] =
            [&tools.ffprobe, &"-v", &"error", &"-show_entries", &"format=duration", &"-of", &"default=nw=1:nk=1"];
        // A line of complaint on stderr may come with the number: only the number counts.
        let seconds =
            probe(&args, input, cwd, cancelled)?.and_then(|text| text.lines().find_map(|line| line.trim().parse::<f64>().ok()));
        let total_us = seconds.filter(|s| s.is_finite() && *s > 0.0).map_or(0, |s| (s * 1_000_000.0) as u64);
        for step in steps.iter_mut() {
            if step.meter == (Meter::Ffmpeg { total_us: 0 }) {
                step.meter = Meter::Ffmpeg { total_us };
            }
        }
    }
    let extract = matches!(action, Action::PdfExtract(_));
    if extract || steps.iter().any(|step| step.meter == Meter::Frames { total: 0 }) {
        let Some(count) = pdf_pages(input, cwd, tools, cancelled)? else { return Ok(()) };
        if let Action::PdfExtract(spec) = action {
            let last = pages(spec).and_then(|ranges| ranges.iter().map(|range| *range.end()).max()).unwrap_or(0);
            if u64::from(last) > count {
                let pages = if count == 1 { tr!("1 page", "1 página").to_string() } else { trf!("{count} pages", "{count} páginas") };
                return Err(io::Error::other(trf!("The PDF has only {pages}", "O PDF tem só {pages}")));
            }
        }
        for step in steps.iter_mut() {
            if step.meter == (Meter::Frames { total: 0 }) {
                step.meter = Meter::Frames { total: count };
            }
        }
    }
    Ok(())
}

/// The pages of a PDF, as `pdfinfo` counts them; `None` when it cannot.
fn pdf_pages(input: &Path, cwd: &Path, tools: &Tools, cancelled: &dyn Fn() -> bool) -> io::Result<Option<u64>> {
    let args: [&dyn AsRef<OsStr>; 1] = [&tools.pdfinfo];
    Ok(probe(&args, input, cwd, cancelled)?.and_then(|text| {
        text.lines().find_map(|line| line.strip_prefix("Pages:").and_then(|n| n.trim().parse::<u64>().ok()))
    }))
}

/// What a quick program (`args`, then `input`) writes; `None` when it is
/// missing or fails: the work goes on without the number.
fn probe(args: &[&dyn AsRef<OsStr>], input: &Path, cwd: &Path, cancelled: &dyn Fn() -> bool) -> io::Result<Option<String>> {
    let mut argv: Vec<std::ffi::OsString> = args.iter().map(|arg| arg.as_ref().to_os_string()).collect();
    argv.push(input.as_os_str().to_os_string());
    output_of(&Step { argv, meter: Meter::Whole }, cwd, cancelled)
}

/// What a quick program writes (both streams); `None` when it is missing or fails.
pub(super) fn output_of(step: &Step, cwd: &Path, cancelled: &dyn Fn() -> bool) -> io::Result<Option<String>> {
    if Tools::missing(std::slice::from_ref(step)).is_some() {
        return Ok(None);
    }
    let mut text = String::new();
    match run_step(step, cwd, cancelled, &mut |line| {
        text.push_str(line);
        text.push('\n');
    }) {
        Ok(()) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::Interrupted => Err(err),
        Err(_) => Ok(None),
    }
}

/// `0.png`: the index, and the extension the programs read the format from.
fn plain_name(index: usize, path: &Path) -> String {
    let ext = lower_ext(path);
    if ext.is_empty() { index.to_string() } else { format!("{index}.{ext}") }
}

/// How far a step is, from one line of its output.
fn reading(meter: &Meter, line: &str) -> Option<f64> {
    match meter {
        Meter::Whole => None,
        Meter::Ffmpeg { total_us } => ffmpeg_out_time(line).filter(|_| *total_us > 0).map(|us| us as f64 / *total_us as f64),
        Meter::Percent => percent(line).map(|value| f64::from(value) / 100.0),
        Meter::Transcreve => transcreve_at(line).filter(|(_, total)| *total > 0).map(|(at, total)| at as f64 / total as f64),
        Meter::Frames { total } => count_done(line).filter(|_| *total > 0).map(|done| done as f64 / *total as f64),
    }
}

/// Moves a finished result to its place. An in-place result, or one told
/// to replace, first sends what is there to the trash; otherwise it never
/// lands on anything and takes a free name ("x 2.webp") instead. Nor does
/// a replace ever trash a result this same run made a moment ago.
fn publish(
    staged: &Path,
    out: &Path,
    job: &Job,
    policy: ConflictPolicy,
    dirs: &TrashDirs,
    undo: &mut Vec<UndoAction>,
) -> io::Result<()> {
    let dir = out.parent().ok_or_else(|| io::Error::other(tr!("Invalid path", "Caminho inválido")))?;
    let name = out.file_name().ok_or_else(|| io::Error::other(tr!("Invalid path", "Caminho inválido")))?;
    let own_input = job.in_place && job.inputs.iter().any(|input| input == out);
    let replace = !made_here(undo, out) && (own_input || policy == ConflictPolicy::Replace);
    if replace && out.symlink_metadata().is_ok() {
        if own_input {
            crate::fsutil::keep_attributes(out, staged, job.strips);
            if let Ok(meta) = fs::metadata(out) {
                let _ = fs::set_permissions(staged, meta.permissions());
            }
        }
        let entry = trash::trash_one_in(dirs, out)?;
        undo.push(UndoAction::RestoreTrash(entry.info_file));
        if crate::fsutil::rename_noreplace(staged, out).is_ok() {
            undo.push(UndoAction::TrashCreated(out.to_path_buf()));
            return Ok(());
        }
    }
    // Something took the name meanwhile: a free one, never over it.
    let published = crate::archives::publish(staged, dir, name)?;
    undo.push(UndoAction::TrashCreated(published));
    Ok(())
}

/// A child in a process group of its own. Dropped unfinished (a cancel, an
/// error), the whole group is killed and the child reaped.
struct Group {
    child: Child,
    group: libc::pid_t,
    reaped: bool,
}

impl Group {
    fn kill(&self) {
        if !self.reaped {
            // SAFETY: kill(2) on the group made at spawn. Its leader is not
            // reaped yet (even as a zombie it holds the id), so the id can
            // belong to no one else.
            unsafe { libc::kill(-self.group, libc::SIGKILL) };
        }
    }

    /// Kills what the program left running in its group, then reaps it.
    fn finish(mut self) -> io::Result<ExitStatus> {
        self.kill();
        let status = self.child.wait();
        self.reaped = true;
        status
    }

    /// The leader has exited (left unreaped, so its group id stays ours).
    fn exited(&self) -> bool {
        // SAFETY: an all-zero siginfo_t is valid; waitid fills it in.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waitid on our own child; WNOWAIT leaves it for Child::wait.
        let result = unsafe {
            libc::waitid(libc::P_PID, self.group as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT)
        };
        // SAFETY: si_pid is set (or left zero) by a successful waitid.
        result == 0 && unsafe { info.si_pid() } != 0
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if !self.reaped {
            self.kill();
            let _ = self.child.wait();
        }
    }
}

/// How long the descendants of a program that exited may keep its pipes open.
const LINGER: Duration = Duration::from_millis(300);

/// Runs one step under `nice -n 10`, in a process group of its own and in
/// `cwd`, handing each line it writes (either stream) to `on_line`. A
/// cancel kills the whole group and waits for it; so does the end, for
/// anything the program left running.
pub fn run_step(step: &Step, cwd: &Path, cancelled: &dyn Fn() -> bool, on_line: &mut dyn FnMut(&str)) -> io::Result<()> {
    let (status, [out, err]) = run_program(step, cwd, cancelled, on_line)?;
    if status.success() {
        Ok(())
    } else {
        let program = step.argv.first().map(|p| p.as_os_str()).unwrap_or(OsStr::new("programa"));
        Err(failure(program, status, if err.0.is_empty() { &out } else { &err }))
    }
}

/// [`run_step`], giving how the program exited (and the last line of
/// stdout and of stderr) rather than an error when it did not succeed.
fn run_program(
    step: &Step,
    cwd: &Path,
    cancelled: &dyn Fn() -> bool,
    on_line: &mut dyn FnMut(&str),
) -> io::Result<(ExitStatus, [Tail; 2])> {
    let (program, args) = step.argv.split_first().ok_or_else(|| io::Error::other(tr!("Empty step", "Passo vazio")))?;
    let nice = Path::new("/usr/bin/nice");
    let mut command = if nice.exists() {
        let mut command = Command::new(nice);
        command.args(["-n", "10"]).arg(program);
        command
    } else {
        Command::new(program)
    };
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // At most 4 threads to OpenMP and onnxruntime (rembg reads this):
        // the machine stays usable while a picture is read or cut out.
        .env("OMP_NUM_THREADS", "4")
        .env("OMP_THREAD_LIMIT", "4")
        .process_group(0);
    // Quack killed outright (no cancel ran) takes the program with it.
    // SAFETY: prctl is async-signal-safe and only marks this child; the
    // mark survives the exec of `nice` and of the program.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let pipes = (child.stdout.take(), child.stderr.take());
    // On Linux a child's id came from a pid_t.
    let group = Group { group: child.id() as libc::pid_t, child, reaped: false };
    let (Some(stdout), Some(stderr)) = pipes else { return Err(io::Error::other(tr!("The program wrote nothing", "Sem saída do programa"))) };
    let mut streams = [Stream::new(Pipe::Out(stdout))?, Stream::new(Pipe::Err(stderr))?];
    let mut tails = [Tail::default(), Tail::default()];
    let mut exited: Option<Instant> = None;
    loop {
        if cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, tr!("Operation canceled", "Operação cancelada")));
        }
        wait_readable(&streams, Duration::from_millis(50));
        for (stream, tail) in streams.iter_mut().zip(&mut tails) {
            stream.drain(&mut |line| {
                tail.push(line, &step.argv);
                on_line(line);
            })?;
        }
        if exited.is_none() && group.exited() {
            exited = Some(Instant::now());
        }
        if exited.is_some_and(|at| streams.iter().all(|s| s.closed) || at.elapsed() > LINGER) {
            break;
        }
    }
    for (stream, tail) in streams.iter_mut().zip(&mut tails) {
        stream.flush(&mut |line| {
            tail.push(line, &step.argv);
            on_line(line);
        });
    }
    Ok((group.finish()?, tails))
}

enum Pipe {
    Out(ChildStdout),
    Err(ChildStderr),
}

impl Pipe {
    fn fd(&self) -> i32 {
        match self {
            Self::Out(pipe) => pipe.as_raw_fd(),
            Self::Err(pipe) => pipe.as_raw_fd(),
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Out(pipe) => pipe.read(buf),
            Self::Err(pipe) => pipe.read(buf),
        }
    }
}

/// One output stream, read without blocking and cut into lines at `\n` or
/// `\r` (progress lines often rewrite themselves with `\r`).
struct Stream {
    pipe: Pipe,
    partial: Vec<u8>,
    closed: bool,
}

impl Stream {
    /// A line longer than this is handed over as it is.
    const MAX_LINE: usize = 64 * 1024;

    fn new(pipe: Pipe) -> io::Result<Self> {
        set_nonblocking(pipe.fd())?;
        Ok(Self { pipe, partial: Vec::new(), closed: false })
    }

    /// Reads what is there now, handing over each whole line.
    fn drain(&mut self, each: &mut dyn FnMut(&str)) -> io::Result<()> {
        let mut chunk = [0u8; 16 * 1024];
        while !self.closed {
            match self.pipe.read(&mut chunk) {
                Ok(0) => self.closed = true,
                Ok(n) => {
                    for &byte in &chunk[..n] {
                        if byte == b'\n' || byte == b'\r' {
                            self.flush(each);
                        } else {
                            self.partial.push(byte);
                            if self.partial.len() >= Self::MAX_LINE {
                                self.flush(each);
                            }
                        }
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    fn flush(&mut self, each: &mut dyn FnMut(&str)) {
        if !self.partial.is_empty() {
            each(&String::from_utf8_lossy(&self.partial));
            self.partial.clear();
        }
    }
}

/// Sleeps until a stream has something, or `timeout`.
fn wait_readable(streams: &[Stream; 2], timeout: Duration) {
    let mut fds: Vec<libc::pollfd> = streams
        .iter()
        .filter(|stream| !stream.closed)
        .map(|stream| libc::pollfd { fd: stream.pipe.fd(), events: libc::POLLIN, revents: 0 })
        .collect();
    if fds.is_empty() {
        std::thread::sleep(timeout.min(Duration::from_millis(15)));
        return;
    }
    // SAFETY: `fds` is a live array of `fds.len()` pollfd entries.
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout.as_millis().min(i32::MAX as u128) as i32) };
}

fn set_nonblocking(fd: i32) -> io::Result<()> {
    crate::procutil::set_nonblocking(fd)
}

/// The last line a program wrote to one stream, for its error, and the
/// plain reason of any line that is a known case.
#[derive(Default)]
struct Tail(String, Option<&'static str>);

impl Tail {
    fn push(&mut self, line: &str, argv: &[std::ffi::OsString]) {
        let line = line.trim();
        if !line.is_empty() {
            self.0 = line.chars().take(200).collect();
            self.1 = self.1.or_else(|| explain(line, argv));
        }
    }
}

fn failure(program: &OsStr, status: ExitStatus, tail: &Tail) -> io::Error {
    use std::os::unix::process::ExitStatusExt;
    if let Some(plain) = tail.1 {
        return io::Error::other(plain);
    }
    let name = Path::new(program).file_name().unwrap_or(program).to_string_lossy();
    let why = if !tail.0.is_empty() {
        tail.0.clone()
    } else if let Some(signal) = status.signal() {
        trf!("stopped by signal {signal}", "parou com o sinal {signal}")
    } else {
        trf!("exited with code {}", "saiu com o código {}", status.code().unwrap_or(-1))
    };
    io::Error::other(format!("{name}: {why}"))
}
