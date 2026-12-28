//! Upscale, Remove background, Copy text and Transcribe against fake
//! programs (shell scripts set in `Tools`): what each is asked, how far it
//! says it is, what lands beside the input, and what a cancel leaves.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::tests::{run, Fixture};
use super::*;
use crate::ops::{ConflictPolicy, OpOutcome, UndoAction};

/// An executable shell script `name` in the fixture's `bin`.
pub(super) fn fake(fx: &Fixture, name: &str, body: &str) -> PathBuf {
    let bin = fx.root.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let path = bin.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Where a fake writes down what it was asked (one argument per line).
pub(super) fn asked(fx: &Fixture, name: &str) -> Vec<String> {
    let text = fs::read_to_string(fx.root.path().join(format!("{name}.args"))).unwrap_or_default();
    text.lines().map(str::to_string).collect()
}

/// The shell line that writes the fake's arguments down.
pub(super) fn record(fx: &Fixture, name: &str) -> String {
    format!("printf '%s\\n' \"$@\" >> '{}'", fx.root.path().join(format!("{name}.args")).display())
}

/// Tools whose programs are all missing, but for those a test sets.
pub(super) fn nothing(fx: &Fixture) -> Tools {
    let none = fx.root.path().join("nenhum");
    let mut tools = Tools::system();
    for program in [
        &mut tools.magick,
        &mut tools.tesseract,
        &mut tools.pdftotext,
        &mut tools.pdftoppm,
        &mut tools.pdfinfo,
        &mut tools.rembg,
        &mut tools.transcreve,
        &mut tools.upscayl,
    ] {
        *program = none.join(program.file_name().unwrap());
    }
    tools.upscayl_models = fx.root.path().join("modelos");
    tools
}

/// Why `action` on `input` fails at once, before it starts.
fn refused(action: Action, input: &Path, tools: &Tools, fx: &Fixture) -> String {
    match run(action, &[input.to_path_buf()], ConflictPolicy::Ask, tools, &fx.trash()) {
        Err(crate::ops::OpFailure::Failed(why)) => why,
        other => panic!("esperava a recusa: {other:?}"),
    }
}

/// Runs `action` until the first progress past zero, then cancels.
pub(super) fn cancelled_run(action: Action, input: &Path, tools: &Tools, fx: &Fixture) -> (OpOutcome, Duration) {
    let cancel = AtomicBool::new(false);
    let start = Instant::now();
    let outcome = execute(&action, &[input.to_path_buf()], ConflictPolicy::Ask, tools, &fx.trash(), &|| {
        // A safety net: a fake that never reports is cancelled anyway.
        cancel.load(Ordering::Relaxed) || start.elapsed() > Duration::from_secs(5)
    }, &mut |p| {
        if p.bytes_done > 0 && p.bytes_done < p.bytes_total {
            cancel.store(true, Ordering::Relaxed);
        }
    })
    .unwrap();
    (outcome, start.elapsed())
}

/// What the panel heard, as (done, total).
pub(super) fn progress_of(action: Action, inputs: &[PathBuf], tools: &Tools, fx: &Fixture) -> (OpOutcome, Vec<(u64, u64)>) {
    let mut seen = Vec::new();
    let outcome = execute(&action, inputs, ConflictPolicy::Ask, tools, &fx.trash(), &|| false, &mut |p| {
        seen.push((p.bytes_done, p.bytes_total))
    })
    .unwrap();
    (outcome, seen)
}

fn upscayl_tools(fx: &Fixture, body: &str) -> Tools {
    let mut tools = nothing(fx);
    tools.upscayl = fake(fx, "upscayl-bin", &format!("{}\n{body}", record(fx, "upscayl")));
    tools.magick = fake(fx, "magick", &format!("{}\nfor last; do :; done\nprintf png > \"$last\"", record(fx, "magick")));
    fs::create_dir_all(&tools.upscayl_models).unwrap();
    for ext in ["param", "bin"] {
        fs::write(tools.upscayl_models.join(format!("remacri-4x.{ext}")), b"modelo").unwrap();
    }
    tools
}

/// The fake upscayl: says how far it is the way upscayl does, then writes `-o`.
const UPSCAYL_WORKS: &str = r#"while [ $# -gt 0 ]; do [ "$1" = -o ] && out=$2; shift; done
for p in 25,00 50,00 100,00; do echo "$p%" >&2; done
printf ampliada > "$out""#;

#[test]
fn upscale_runs_remacri_with_a_small_tile_and_reports_upscayls_percent() {
    let fx = Fixture::new();
    let tools = upscayl_tools(&fx, UPSCAYL_WORKS);
    let capa = fx.dir().join("capa.png");
    fs::write(&capa, b"png").unwrap();
    let (outcome, seen) = progress_of(Action::Upscale(2), std::slice::from_ref(&capa), &tools, &fx);
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    let out = fx.dir().join("capa-2x.png");
    assert_eq!(fs::read(&out).unwrap(), b"ampliada");
    assert_eq!(outcome.undo, vec![UndoAction::TrashCreated(out)]);
    let args = asked(&fx, "upscayl");
    let pair = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].clone());
    assert_eq!(pair("-s").as_deref(), Some("2"));
    assert_eq!(pair("-n").as_deref(), Some("remacri-4x"));
    assert_eq!(pair("-t").as_deref(), Some("192"));
    assert_eq!(pair("-f").as_deref(), Some("png"));
    assert_eq!(pair("-m").map(PathBuf::from), Some(tools.upscayl_models.clone()));
    // A PNG is read as it is, through its link in the working folder.
    assert_eq!(pair("-i").as_deref(), Some(".entrada/0.png"));
    assert!(asked(&fx, "magick").is_empty());
    // "25,00%" and "50,00%" move the bar.
    assert!(seen.contains(&(2_500, 10_000)) && seen.contains(&(5_000, 10_000)), "{seen:?}");
    assert_eq!(seen.last(), Some(&(10_000, 10_000)));

    // 4×, from a JPEG: turned upright into a PNG first, then upscayl.
    let foto = fx.dir().join("foto.jpg");
    fs::write(&foto, b"jpg").unwrap();
    let outcome = run(Action::Upscale(4), &[foto], ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.completed, 1, "{:?}", outcome.failed);
    assert!(fx.dir().join("foto-4x.png").is_file());
    assert!(asked(&fx, "magick").contains(&"-auto-orient".to_string()));
    let args = asked(&fx, "upscayl");
    assert!(args.windows(2).any(|w| w == ["-s", "4"]) && args.windows(2).any(|w| w == ["-i", "entrada.png"]), "{args:?}");
}

#[test]
fn upscale_without_its_program_or_model_says_which() {
    let fx = Fixture::new();
    let capa = fx.dir().join("capa.png");
    fs::write(&capa, b"png").unwrap();
    let mut tools = upscayl_tools(&fx, UPSCAYL_WORKS);
    fs::remove_file(tools.upscayl_models.join("remacri-4x.bin")).unwrap();
    // Said before asking about the result already there.
    fs::write(fx.dir().join("capa-2x.png"), b"velha").unwrap();
    assert_eq!(refused(Action::Upscale(2), &capa, &tools, &fx), "The remacri-4x model is missing");
    tools.upscayl = fx.root.path().join("nenhum/upscayl-bin");
    assert_eq!(refused(Action::Upscale(2), &capa, &tools, &fx), "upscayl-bin is not installed");
    assert_eq!(fx.listing(), ["capa-2x.png", "capa.png"]);
}

#[test]
fn cancelling_an_upscale_stops_upscayl_and_leaves_nothing() {
    let fx = Fixture::new();
    let pid = fx.root.path().join("upscayl.pid");
    let tools = upscayl_tools(&fx, &format!("echo $$ > '{}'\necho '10,00%' >&2\nexec sleep 30", pid.display()));
    let capa = fx.dir().join("capa.png");
    fs::write(&capa, b"png").unwrap();
    let (outcome, took) = cancelled_run(Action::Upscale(2), &capa, &tools, &fx);
    assert!(outcome.cancelled && outcome.completed == 0, "{outcome:?}");
    assert!(took < Duration::from_secs(4), "{took:?}");
    assert_eq!(fx.listing(), ["capa.png"]);
    let pid = fs::read_to_string(&pid).unwrap();
    assert!(!Path::new(&format!("/proc/{}", pid.trim())).exists(), "o upscayl continua vivo");
}

fn rembg_tools(fx: &Fixture, body: &str) -> Tools {
    let mut tools = nothing(fx);
    tools.rembg = fake(fx, "rembg", &format!("{}\n{body}", record(fx, "rembg")));
    tools.magick = fake(fx, "magick", "for last; do :; done\nprintf png > \"$last\"");
    tools
}

#[test]
fn remove_background_runs_rembg_with_the_general_model() {
    let fx = Fixture::new();
    let tools = rembg_tools(&fx, "for last; do :; done\nprintf recortada > \"$last\"");
    let foto = fx.dir().join("foto.jpg");
    fs::write(&foto, b"jpg").unwrap();
    let outcome = run(Action::RemoveBackground, std::slice::from_ref(&foto), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    let out = fx.dir().join("foto-no-background.png");
    assert_eq!(fs::read(&out).unwrap(), b"recortada");
    assert_eq!(outcome.undo, vec![UndoAction::TrashCreated(out)]);
    // A JPEG goes straight in: rembg turns it upright itself.
    assert_eq!(asked(&fx, "rembg"), ["i", "-m", "isnet-general-use", ".entrada/0.jpg", "0.png"]);

    // A HEIC (rembg cannot read it) becomes a PNG first.
    let heic = fx.dir().join("foto.heic");
    fs::write(&heic, b"heic").unwrap();
    fs::remove_file(fx.root.path().join("rembg.args")).unwrap();
    let outcome = run(Action::RemoveBackground, &[heic], ConflictPolicy::KeepBoth, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.undo, vec![UndoAction::TrashCreated(fx.dir().join("foto-no-background 2.png"))]);
    assert_eq!(asked(&fx, "rembg")[3], "entrada.png");

    assert_eq!(refused(Action::RemoveBackground, &foto, &nothing(&fx), &fx), "rembg is not installed");
}

#[test]
fn cancelling_remove_background_stops_rembg_and_leaves_nothing() {
    let fx = Fixture::new();
    let tools = rembg_tools(&fx, "exec sleep 30");
    let foto = fx.dir().join("foto.png");
    fs::write(&foto, b"png").unwrap();
    let start = Instant::now();
    let outcome = execute(
        &Action::RemoveBackground,
        std::slice::from_ref(&foto),
        ConflictPolicy::Ask,
        &tools,
        &fx.trash(),
        &|| start.elapsed() > Duration::from_millis(300),
        &mut |_| {},
    )
    .unwrap();
    assert!(outcome.cancelled && outcome.completed == 0, "{outcome:?}");
    assert!(start.elapsed() < Duration::from_secs(4));
    assert_eq!(fx.listing(), ["foto.png"]);
}

fn ocr_tools(fx: &Fixture, tesseract: &str) -> Tools {
    let mut tools = nothing(fx);
    tools.magick = fake(fx, "magick", "for last; do :; done\nprintf png > \"$last\"");
    tools.tesseract = fake(fx, "tesseract", &format!("{}\n{tesseract}", record(fx, "tesseract")));
    tools.ocr_languages = "por+eng".into();
    tools
}

#[test]
fn text_is_read_in_the_installed_languages_with_english_last() {
    let listed = |names: &str| installed_languages(&format!("List of available languages in \"/usr/share/tessdata/\" (3):\n{names}"));
    assert_eq!(listed("eng\nosd\npor\n"), "por+eng");
    assert_eq!(listed("deu\nscript/Latin\nspa\n"), "deu+spa");
    // Nothing said (no tesseract): the step then names what is missing.
    assert_eq!(installed_languages(""), "eng");
    assert_eq!(listed("afr\namh\nara\neng\npor\nspa\n"), "eng");
}

#[test]
fn copy_text_reads_pictures_with_tesseract_and_keeps_nothing_beside_them() {
    let fx = Fixture::new();
    let tools = ocr_tools(&fx, r#"printf 'Olá,   \nmundo da %s\n\n\n\n\f' "$1" > "$2.txt""#);
    let nota = fx.dir().join("nota.png");
    let foto = fx.dir().join("foto.jpg");
    fs::write(&nota, b"png").unwrap();
    fs::write(&foto, b"jpg").unwrap();
    // A folder that cannot be written in: reading needs none of it.
    fs::set_permissions(fx.dir(), fs::Permissions::from_mode(0o555)).unwrap();
    let outcome = run(Action::CopyText, &[nota, foto], ConflictPolicy::Ask, &tools, &fx.trash());
    fs::set_permissions(fx.dir(), fs::Permissions::from_mode(0o755)).unwrap();
    let outcome = outcome.unwrap();
    assert_eq!((outcome.completed, &outcome.failed), (2, &Vec::new()));
    assert!(outcome.undo.is_empty());
    assert_eq!(outcome.text.as_deref(), Some("Olá,\nmundo da .entrada/0.png\n\nOlá,\nmundo da entrada.png"));
    let args = asked(&fx, "tesseract");
    assert_eq!(args[..5], [".entrada/0.png", "text", "-l", "por+eng", "entrada.png"]);
    assert_eq!(fx.listing(), ["foto.jpg", "nota.png"]);
}

#[test]
fn copy_text_takes_a_pdfs_own_text_and_reads_a_scanned_one_page_by_page() {
    let fx = Fixture::new();
    let mut tools = ocr_tools(&fx, r#"printf 'lida %s\n' "$(cat "$1")" > "$2.txt""#);
    tools.pdftotext = fake(&fx, "pdftotext", "for last; do :; done\nprintf 'Capítulo 1\\n\\fCapítulo 2\\n' > \"$last\"");
    let livro = fx.dir().join("livro.pdf");
    fs::write(&livro, b"%PDF").unwrap();
    let outcome = run(Action::CopyText, std::slice::from_ref(&livro), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.text.as_deref(), Some("Capítulo 1\n\nCapítulo 2"));
    assert!(asked(&fx, "tesseract").is_empty(), "a PDF with text skips the OCR");

    // Only page breaks: a scan. Each page is drawn, read and thrown away.
    tools.pdftotext = fake(&fx, "pdftotext", "for last; do :; done\nprintf '\\f\\f\\f' > \"$last\"");
    let pictures = fx.root.path().join("desenhadas");
    tools.pdftoppm = fake(
        &fx,
        "pdftoppm",
        &format!("{}\nfor last; do :; done\nprintf \"p$2\" > \"$last.png\"\nls >> '{}'", record(&fx, "pdftoppm"), pictures.display()),
    );
    let (outcome, seen) = progress_of(Action::CopyText, std::slice::from_ref(&livro), &tools, &fx);
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    assert_eq!(outcome.text.as_deref(), Some("lida p1\n\nlida p2\n\nlida p3"));
    let args = asked(&fx, "pdftoppm");
    assert_eq!(args[..12], ["-f", "1", "-l", "1", "-r", "300", "-gray", "-png", "-singlefile", ".entrada/0.pdf", "page", "-f"]);
    // Never more than the page at hand in the working folder.
    let drawn = fs::read_to_string(&pictures).unwrap();
    assert!(drawn.lines().all(|name| name != "page.txt"), "{drawn}");
    assert_eq!(drawn.lines().filter(|name| *name == "page.png").count(), 3);
    assert!(seen.contains(&(3_333, 10_000)) && seen.contains(&(6_666, 10_000)), "{seen:?}");
    assert_eq!(seen.last(), Some(&(10_000, 10_000)));

    // A typed cover on a scan: the cover as it is, the scanned pages read.
    tools.pdftotext = fake(&fx, "pdftotext", "for last; do :; done\nprintf 'Contrato\\f\\f\\f' > \"$last\"");
    fs::remove_file(fx.root.path().join("pdftoppm.args")).unwrap();
    let outcome = run(Action::CopyText, std::slice::from_ref(&livro), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.text.as_deref(), Some("Contrato\n\nlida p2\n\nlida p3"));
    let drawn: Vec<String> = asked(&fx, "pdftoppm").chunks(11).map(|args| args[1].clone()).collect();
    assert_eq!(drawn, ["2", "3"]);
}

#[test]
fn copy_text_with_nothing_to_read_or_no_program_says_so() {
    let fx = Fixture::new();
    let tools = ocr_tools(&fx, r#"printf '  \n\f' > "$2.txt""#);
    let branca = fx.dir().join("branca.png");
    fs::write(&branca, b"png").unwrap();
    let outcome = run(Action::CopyText, std::slice::from_ref(&branca), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.failed, vec![(branca.clone(), "No text found".to_string())]);
    assert_eq!(outcome.text, None);
    assert_eq!(refused(Action::CopyText, &branca, &nothing(&fx), &fx), "tesseract is not installed");

    // A scan, on a machine with pdftotext but no tesseract.
    let mut tools = nothing(&fx);
    tools.pdftotext = fake(&fx, "pdftotext", "for last; do :; done\n: > \"$last\"");
    tools.pdftoppm = fake(&fx, "pdftoppm", "exit 0");
    let scan = fx.dir().join("scan.pdf");
    fs::write(&scan, b"%PDF").unwrap();
    let outcome = run(Action::CopyText, std::slice::from_ref(&scan), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.failed, vec![(scan, "tesseract is not installed".to_string())]);
}

#[test]
fn cancelling_copy_text_mid_scan_copies_nothing() {
    let fx = Fixture::new();
    let mut tools = ocr_tools(&fx, r#"[ "$(cat "$1")" = p2 ] && exec sleep 30
printf 'lida\n' > "$2.txt""#);
    tools.pdftotext = fake(&fx, "pdftotext", "for last; do :; done\nprintf '\\f\\f\\f' > \"$last\"");
    tools.pdftoppm = fake(&fx, "pdftoppm", "for last; do :; done\nprintf \"p$2\" > \"$last.png\"");
    let scan = fx.dir().join("scan.pdf");
    fs::write(&scan, b"%PDF").unwrap();
    let (outcome, took) = cancelled_run(Action::CopyText, &scan, &tools, &fx);
    assert!(outcome.cancelled, "{outcome:?}");
    assert_eq!(outcome.text, None, "half the text would pass for all of it");
    assert!(took < Duration::from_secs(4), "{took:?}");
}

/// A fake `transcreve`: started on a file it says `first`; asked to wait,
/// it answers from `waits`, one per call (the last one repeats).
fn transcreve_tools(fx: &Fixture, first: &str, waits: &[&str]) -> Tools {
    let state = fx.root.path().join("transcreve");
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("2026-10-29_aula-texto.txt"), "Olá, turma.\n\nSegundo parágrafo.\n").unwrap();
    fs::write(state.join("2026-10-29_aula-segments.tsv"), "0.00\t2.50\tOlá, turma.\n3.00\t3725.25\tSegundo parágrafo.\n").unwrap();
    let mut cases = String::new();
    for (n, wait) in waits.iter().enumerate() {
        cases.push_str(&format!("  {}) {wait} ;;\n", n + 1));
    }
    let last = waits.last().copied().unwrap_or("exit 1");
    let body = format!(
        r#"D='{dir}'
stem=2026-10-29_aula
{record}
if [ "$1" = --espera ]; then
  n=$(cat "$D/n" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "$D/n"
  case $n in
{cases}  *) {last} ;;
  esac
fi
{first}"#,
        dir = state.display(),
        record = record(fx, "transcreve"),
    );
    let mut tools = nothing(fx);
    tools.transcreve = fake(fx, "transcreve", &body);
    tools
}

const STARTED: &str = r#"echo "disparado: $stem (1h02min de áudio, estimativa ~3min06s)"; echo "unidade:    transcreve-$stem""#;
const DONE: &str = r#"echo "pronto: $stem (1h02min, 20,0x tempo real, large-v3 cuda)"; echo "texto:      $D/$stem-texto.txt"; echo "log:        $D/$stem.log"; exit 0"#;

fn running(at: &str) -> String {
    format!(r#"echo "ainda rodando: $stem · 12:00:01 250 segments, at {at} of 01:02:00"; echo "rode de novo: transcreve --espera $stem"; exit 75"#)
}

#[test]
fn transcribe_follows_transcreve_and_writes_text_and_subtitles() {
    let fx = Fixture::new();
    let (quarter, half) = (running("00:15:30"), running("00:31:00"));
    let tools = transcreve_tools(&fx, STARTED, &[&quarter, &half, DONE]);
    let aula = fx.dir().join("aula.mp4");
    fs::write(&aula, b"video").unwrap();
    let (outcome, seen) = progress_of(Action::Transcribe, std::slice::from_ref(&aula), &tools, &fx);
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    let (txt, srt) = (fx.dir().join("aula.txt"), fx.dir().join("aula.srt"));
    assert_eq!(outcome.undo, vec![UndoAction::TrashCreated(txt.clone()), UndoAction::TrashCreated(srt.clone())]);
    assert_eq!(fs::read_to_string(&txt).unwrap(), "Olá, turma.\n\nSegundo parágrafo.\n");
    assert_eq!(
        fs::read_to_string(&srt).unwrap(),
        "1\n00:00:00,000 --> 00:00:02,500\nOlá, turma.\n\n2\n00:00:03,000 --> 01:02:05,250\nSegundo parágrafo.\n\n"
    );
    // transcreve reads the file itself, never the link to it: it names its files after it.
    let args = asked(&fx, "transcreve");
    assert_eq!(args[0], aula.to_string_lossy());
    assert_eq!(args[1..], ["--espera", "2026-10-29_aula", "--max", "15"].repeat(3));
    assert!(seen.contains(&(2_500, 10_000)) && seen.contains(&(5_000, 10_000)), "{seen:?}");
    assert_eq!(seen.last(), Some(&(10_000, 10_000)));
    assert_eq!(fx.listing(), ["aula.mp4", "aula.srt", "aula.txt"]);
}

#[test]
fn a_short_transcription_done_at_once_is_not_followed() {
    let fx = Fixture::new();
    // Inline: transcreve prints the report and then the text itself.
    let inline = format!(r#"{}; echo; echo 'pronto: isto é fala, não relatório'; echo 'texto: /falso-texto.txt'"#, DONE.trim_end_matches("; exit 0"));
    let tools = transcreve_tools(&fx, &inline, &["exit 1"]);
    let aula = fx.dir().join("aula.ogg");
    fs::write(&aula, b"som").unwrap();
    let outcome = run(Action::Transcribe, std::slice::from_ref(&aula), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    assert_eq!(asked(&fx, "transcreve").len(), 1, "no --espera");
    assert!(fs::read_to_string(fx.dir().join("aula.srt")).unwrap().starts_with("1\n00:00:00,000 --> 00:00:02,500\n"));
}

#[test]
fn a_failed_transcription_says_why_and_leaves_nothing() {
    let fx = Fixture::new();
    let failed = r#"echo "FALHOU: $stem"; echo '12:00:00 GPU free 900 MiB < 5200, waiting'; echo '12:30:00 FALHOU: placa ocupada por outra transcrição por 30min00s'; exit 1"#;
    let tools = transcreve_tools(&fx, STARTED, &[failed]);
    let aula = fx.dir().join("aula.mp4");
    fs::write(&aula, b"video").unwrap();
    let outcome = run(Action::Transcribe, std::slice::from_ref(&aula), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.failed, vec![(aula.clone(), "transcreve: placa ocupada por outra transcrição por 30min00s".to_string())]);
    assert_eq!(fx.listing(), ["aula.mp4"]);

    let erring = transcreve_tools(&fx, "echo 'erro: arquivo não existe: x' >&2; exit 1", &[]);
    let outcome = run(Action::Transcribe, std::slice::from_ref(&aula), ConflictPolicy::Ask, &erring, &fx.trash()).unwrap();
    assert_eq!(outcome.failed, vec![(aula.clone(), "transcreve: erro: arquivo não existe: x".to_string())]);
    assert_eq!(refused(Action::Transcribe, &aula, &nothing(&fx), &fx), "transcreve is not installed");
}

#[test]
fn cancelling_a_transcription_stops_following_and_leaves_nothing() {
    let fx = Fixture::new();
    let tools = transcreve_tools(&fx, STARTED, &[&running("00:10:00"), "exec sleep 30"]);
    let aula = fx.dir().join("aula.mp4");
    fs::write(&aula, b"video").unwrap();
    let (outcome, took) = cancelled_run(Action::Transcribe, &aula, &tools, &fx);
    assert!(outcome.cancelled && outcome.completed == 0, "{outcome:?}");
    assert!(took < Duration::from_secs(4), "{took:?}");
    assert_eq!(fx.listing(), ["aula.mp4"]);
}

#[test]
fn transcreves_report_parses() {
    assert_eq!(transcreve_stem("pronto: 2026-10-29_aula (4min00s, 20,0x tempo real, large-v3 cuda)"), Some("2026-10-29_aula"));
    assert_eq!(transcreve_stem("disparado: 2026-10-29_14-03-22 (1h de áudio, estimativa ~3min)"), Some("2026-10-29_14-03-22"));
    assert_eq!(transcreve_stem("já em andamento: x_2 (unidade transcreve-x_2). Acompanhe com: …"), Some("x_2"));
    assert_eq!(transcreve_stem("a placa não está livre agora; o áudio curto virou job"), None);
    assert_eq!(
        transcreve_files("texto:      /home/p/Documentos/t/x-texto.txt"),
        Some((PathBuf::from("/home/p/Documentos/t/x-texto.txt"), PathBuf::from("/home/p/Documentos/t/x-segments.tsv")))
    );
    assert_eq!(transcreve_files("texto: falado, não um caminho"), None);
    assert_eq!(transcreve_files("leitura:    /t/x-leitura.txt"), None);
    let said = |lines: &[&str]| lines.iter().map(|line| line.to_string()).collect::<Vec<_>>();
    assert_eq!(transcreve_failure(&said(&["FALHOU: x", "12:00 FALHOU: sem placa"])), "sem placa");
    assert_eq!(transcreve_failure(&said(&["FALHOU: x", "Traceback", "RuntimeError: boom", ""])), "RuntimeError: boom");
    assert_eq!(transcreve_failure(&said(&["erro: arquivo não existe"])), "arquivo não existe");
    assert_eq!(transcreve_failure(&[]), "failed");
}

#[test]
fn only_a_mostly_scanned_pdf_has_its_blank_pages_read() {
    let pages = |raw: &str| pdf_text_pages(raw);
    assert_eq!(pages("Um\u{c}Dois\u{c}"), (vec!["Um".to_string(), "Dois".to_string()], vec![]));
    // A photo page amid text stays out: it would read as noise.
    assert_eq!(pages("Um\u{c}\u{c}Três\u{c}").1, Vec::<u64>::new());
    assert_eq!(pages("Capa\u{c}\u{c}\u{c}").1, vec![2, 3]);
    assert_eq!(pages("\u{c}\u{c}").1, vec![1, 2]);
    assert_eq!(pages("Um\u{c}\u{c}").1, vec![2]);
    assert_eq!(pages("").1, vec![1]);
}

#[test]
fn subtitles_and_text_come_out_clean() {
    let tsv = "0.00\t1.234\tUm.\nlixo\n2.5\t2.0\tVolta no tempo.\n3\t4\t   \n3661.5\t3662\tUma hora depois.\n";
    assert_eq!(
        srt(tsv),
        "1\n00:00:00,000 --> 00:00:01,234\nUm.\n\n2\n00:00:02,500 --> 00:00:02,500\nVolta no tempo.\n\n3\n01:01:01,500 --> 01:01:02,000\nUma hora depois.\n\n"
    );
    assert_eq!(srt(""), "");
    assert_eq!(clean_text("  \n\nUm  \n dois\n\n\n\u{c}três\u{c}\n"), "Um\n dois\n\ntrês");
    assert_eq!(clean_text("\u{c}\u{c} \n"), "");
}

#[test]
fn only_pictures_lose_their_background_and_videos_upscale_only_2x() {
    let tools = Tools::system();
    let (video, out) = (PathBuf::from("/v/a.mp4"), [PathBuf::from("/v/a-2x.mp4")]);
    assert!(steps(&Action::Upscale(4), std::slice::from_ref(&video), &out, &tools).is_empty());
    assert!(steps(&Action::Upscale(3), &[PathBuf::from("/i/a.png")], &[PathBuf::from("/i/a-3x.png")], &tools).is_empty());
    assert!(steps(&Action::RemoveBackground, std::slice::from_ref(&video), &out, &tools).is_empty());
    assert_eq!(missing_model(&Action::RemoveBackground, &video, &tools), None);
}

/// This machine's programs, when it has them all; otherwise says which not.
pub(super) fn real(programs: impl Fn(&Tools) -> Vec<PathBuf>) -> Option<Tools> {
    let tools = Tools::system();
    let missing: Vec<PathBuf> = programs(&tools).into_iter().filter(|program| !super::executable(program)).collect();
    if !missing.is_empty() {
        eprintln!("missing {missing:?}: test skipped");
    }
    missing.is_empty().then_some(tools)
}

/// Runs a program to make a test file; panics with what it said otherwise.
pub(super) fn make(argv: &[&dyn AsRef<std::ffi::OsStr>]) {
    let step = Step { argv: super::os(argv), meter: Meter::Whole };
    run_step(&step, Path::new("/"), &|| false, &mut |_| {}).unwrap_or_else(|err| panic!("{:?}: {err}", step.argv));
}

#[test]
fn copy_text_reads_for_real_a_picture_a_pdf_and_a_scan() {
    let Some(tools) = real(|t| vec![t.magick.clone(), t.tesseract.clone(), t.gs.clone(), t.pdftotext.clone(), t.pdftoppm.clone(), t.pdfinfo.clone()])
    else {
        return;
    };
    let fx = Fixture::new();
    let picture = fx.dir().join("aviso.png");
    let words = ["-size", "900x220", "xc:white", "-fill", "black", "-pointsize", "64", "-annotate", "+30+90", "Quack copia", "-annotate", "+30+180", "texto lido"];
    let mut argv: Vec<&dyn AsRef<std::ffi::OsStr>> = vec![&tools.magick];
    argv.extend(words.iter().map(|word| word as &dyn AsRef<std::ffi::OsStr>));
    argv.push(&picture);
    make(&argv);
    let text = |input: &Path| run(Action::CopyText, &[input.to_path_buf()], ConflictPolicy::Ask, &tools, &fx.trash()).unwrap().text;
    assert_eq!(text(&picture).as_deref(), Some("Quack copia\ntexto lido"));

    // A PDF with text in it, as gs writes one.
    let pdf = fx.dir().join("carta.pdf");
    let mut out = std::ffi::OsString::from("-sOutputFile=");
    out.push(&pdf);
    make(&[&tools.gs, &"-q", &"-dSAFER", &"-dBATCH", &"-dNOPAUSE", &"-sDEVICE=pdfwrite", &out, &"-c",
        &"/Helvetica findfont 30 scalefont setfont 72 700 moveto (Carta do Quack) show showpage"]);
    assert_eq!(text(&pdf).as_deref(), Some("Carta do Quack"));

    // The picture as a PDF page: no text in it, only pixels.
    let scan = fx.dir().join("scan.pdf");
    make(&[&tools.magick, &picture, &scan]);
    assert_eq!(text(&scan).as_deref(), Some("Quack copia\ntexto lido"));
    assert_eq!(fx.listing(), ["aviso.png", "carta.pdf", "scan.pdf"]);
}

/// Where the hand-run tests below leave what they made, to look at.
pub(super) fn kept(name: &str) -> PathBuf {
    let dir = std::env::var_os("QUACK_REAL_DIR").map_or_else(|| std::env::temp_dir().join("quack-acoes-real"), PathBuf::from);
    let dir = dir.join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// "WxH" of a picture.
fn real_size(path: &Path) -> String {
    let step = Step { argv: super::os(&[&super::which("identify"), &"-format", &"%wx%h", &path]), meter: Meter::Whole };
    let mut said = String::new();
    run_step(&step, Path::new("/"), &|| false, &mut |line| said.push_str(line)).unwrap();
    said
}

/// Uses the GPU: run by hand, once, then look for a GPU fault
/// (`journalctl -k --since -5min | grep -i xid`).
#[test]
#[ignore = "uses the GPU: run it by hand"]
fn real_upscale_doubles_a_picture_on_the_gpu() {
    let tools = real(|t| vec![t.magick.clone(), t.upscayl.clone()]).expect("faltam programas");
    let dir = kept("ampliar");
    let picture = dir.join("rosa.png");
    make(&[&tools.magick, &"rose:", &"-resize", &"256x256!", &picture]);
    let fx = Fixture::new();
    let mut seen = Vec::new();
    let started = Instant::now();
    let outcome = execute(&Action::Upscale(2), std::slice::from_ref(&picture), ConflictPolicy::Ask, &tools, &fx.trash(), &|| false, &mut |p| {
        seen.push(p.bytes_done)
    })
    .unwrap();
    eprintln!("ampliar: {:?}, progresso {seen:?}", started.elapsed());
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    assert_eq!(real_size(&dir.join("rosa-2x.png")), "512x512");
    assert!(seen.iter().any(|done| *done > 0 && *done < 10_000), "no upscayl progress: {seen:?}");
}

#[test]
#[ignore = "heavy on the CPU (and downloads the model the first time): run it by hand"]
fn real_remove_background_cuts_a_picture_out() {
    let tools = real(|t| vec![t.magick.clone(), t.rembg.clone()]).expect("faltam programas");
    let dir = kept("fundo");
    let picture = dir.join("bola.jpg");
    make(&[&tools.magick, &"-size", &"320x240", &"xc:#3b7dd8", &"-fill", &"#f2b134", &"-draw", &"circle 160,120 160,40", &picture]);
    let fx = Fixture::new();
    let started = Instant::now();
    let outcome = run(Action::RemoveBackground, std::slice::from_ref(&picture), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    eprintln!("remove background: {:?}", started.elapsed());
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    let out = dir.join("bola-no-background.png");
    assert_eq!(real_size(&out), "320x240");
    // The corner was background: now see-through. The ball's middle stays.
    let alpha = |at: &str| {
        let step = Step {
            argv: super::os(&[&tools.magick, &out, &"-format", &format!("%[fx:p{{{at}}}.a]"), &"info:"]),
            meter: Meter::Whole,
        };
        let mut said = String::new();
        run_step(&step, Path::new("/"), &|| false, &mut |line| said.push_str(line)).unwrap();
        said.trim().parse::<f64>().unwrap()
    };
    assert!(alpha("5,5") < 0.1 && alpha("160,120") > 0.9, "canto {} centro {}", alpha("5,5"), alpha("160,120"));
}

/// Uses the GPU (or waits for it): run by hand with `QUACK_REAL_AUDIO`
/// pointing at a short recording of speech, and `TRANSCREVE_DIR` at a
/// folder of its own, so the test stays out of the real transcriptions.
#[test]
#[ignore = "uses the GPU: run it by hand"]
fn real_transcription_writes_text_and_subtitles() {
    let tools = real(|t| vec![t.transcreve.clone()]).expect("transcreve is missing");
    assert!(std::env::var_os("TRANSCREVE_DIR").is_some(), "point TRANSCREVE_DIR at a test folder");
    let audio = PathBuf::from(std::env::var_os("QUACK_REAL_AUDIO").expect("point QUACK_REAL_AUDIO at a short audio file"));
    let dir = kept("transcrever");
    let input = dir.join(audio.file_name().unwrap());
    fs::copy(&audio, &input).unwrap();
    let fx = Fixture::new();
    let mut seen = Vec::new();
    let started = Instant::now();
    let outcome = execute(&Action::Transcribe, std::slice::from_ref(&input), ConflictPolicy::Ask, &tools, &fx.trash(), &|| false, &mut |p| {
        seen.push((started.elapsed().as_secs(), p.bytes_done))
    })
    .unwrap();
    seen.dedup_by_key(|(_, done)| *done);
    eprintln!("transcrever: {:?}, progresso {seen:?}", started.elapsed());
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    let text = fs::read_to_string(input.with_extension("txt")).unwrap();
    let subtitles = fs::read_to_string(input.with_extension("srt")).unwrap();
    eprintln!("--- txt\n{text}--- srt\n{subtitles}");
    assert!(!text.trim().is_empty());
    assert!(subtitles.starts_with("1\n00:00:"), "{subtitles}");
}
