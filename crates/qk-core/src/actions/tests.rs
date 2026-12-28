use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::*;
use crate::ops::{apply_undo_in, ConflictPolicy, OpFailure, OpOutcome, UndoAction};
use crate::trash::TrashDirs;

pub(super) fn p(path: &str) -> PathBuf {
    PathBuf::from(path)
}

fn names(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().map(|path| path.to_string_lossy().into_owned()).collect()
}

#[test]
fn each_extension_has_its_class() {
    assert_eq!(FileClass::of("png"), Some(FileClass::Image));
    assert_eq!(FileClass::of("heic"), Some(FileClass::Image));
    assert_eq!(FileClass::of("cr2"), Some(FileClass::Image));
    assert_eq!(FileClass::of("mkv"), Some(FileClass::Video));
    assert_eq!(FileClass::of("flac"), Some(FileClass::Audio));
    assert_eq!(FileClass::of("pdf"), Some(FileClass::Pdf));
    assert_eq!(FileClass::of("txt"), None);
    assert_eq!(FileClass::of("svg"), None);
    assert_eq!(FileClass::of_path(Path::new("/a/Foto.JPG")), Some(FileClass::Image));
    assert_eq!(FileClass::of_path(Path::new("/a/sem-extensao")), None);
}

#[test]
fn the_menu_hides_the_files_own_format_and_offers_merges_only_for_many() {
    use Action::*;
    let png = menu(FileClass::Image, "png", 1, true);
    assert_eq!(png.convert, vec![vec![To(Format::Jpeg), To(Format::Webp), To(Format::Avif)], vec![To(Format::Pdf)]]);
    assert_eq!(
        png.more,
        vec![
            vec![Upscale(2), Upscale(4), RemoveBackground],
            vec![Compress1920, OptimizeLossless, WebpLossless, Thumb256, AdFormats, WhiteBorder],
            vec![CopyText, StripMetadata],
        ]
    );
    let jpeg = menu(FileClass::Image, "jpeg", 1, true);
    assert!(!jpeg.convert[0].contains(&To(Format::Jpeg)));
    assert!(jpeg.more[1].contains(&OptimizeLossless));
    // Lossless optimizing is only for JPEG and PNG.
    assert!(!menu(FileClass::Image, "webp", 1, true).more[1].contains(&OptimizeLossless));
    assert_eq!(To(Format::Pdf).label(FileClass::Image, 1), "PDF");
    assert_eq!(To(Format::Pdf).label(FileClass::Image, 3), "Combine into PDF");

    let video = menu(FileClass::Video, "mp4", 1, true);
    assert_eq!(video.convert, vec![vec![To(Format::Gif)], vec![To(Format::Mp3), To(Format::Flac), To(Format::Ogg)]]);
    assert_eq!(To(Format::Mp3).label(FileClass::Video, 1), "MP3 audio");
    assert_eq!(video.more, vec![vec![VideoCompress, VideoProxy, AdFormats, Upscale(2)], vec![Transcribe, StripMetadata]]);

    let audio = menu(FileClass::Audio, "flac", 1, true);
    assert_eq!(audio.convert, vec![vec![To(Format::Mp3), To(Format::Ogg)]]);
    assert_eq!(To(Format::Mp3).label(FileClass::Audio, 1), "MP3");
    assert_eq!(audio.more, vec![vec![Normalize, Transcribe, StripMetadata]]);
    // Without the program, no row offers it.
    assert_eq!(menu(FileClass::Audio, "flac", 1, false).more, vec![vec![Normalize, StripMetadata]]);

    let one_pdf = menu(FileClass::Pdf, "pdf", 1, true);
    assert_eq!(one_pdf.convert, vec![vec![To(Format::PngPages), To(Format::Cbz)]]);
    assert_eq!(one_pdf.more, vec![vec![PdfCompress, CopyText, PdfExtract(String::new())]]);
    assert_eq!(PdfExtract(String::new()).label(FileClass::Pdf, 1), "Extract pages…");
    assert_eq!(menu(FileClass::Pdf, "pdf", 2, true).more, vec![vec![PdfCompress, CopyText, PdfMerge]]);
}

#[test]
fn titles_and_toasts_agree_with_the_count() {
    let webp = Action::To(Format::Webp);
    assert_eq!(webp.title(FileClass::Image, 12), "Converting 12 images to WebP");
    assert_eq!(webp.done(FileClass::Image, 12), "12 images converted to WebP");
    assert_eq!(webp.done(FileClass::Image, 1), "1 image converted to WebP");
    assert_eq!(Action::To(Format::Pdf).title(FileClass::Image, 3), "Combining 3 images into a PDF");
    assert_eq!(Action::To(Format::Pdf).done(FileClass::Image, 3), "PDF made from 3 images");
    assert_eq!(Action::To(Format::Mp3).done(FileClass::Video, 2), "2 videos converted to MP3");
    assert_eq!(Action::VideoCompress.done(FileClass::Video, 1), "1 video compressed");
    assert_eq!(webp.verb(), "Converting");
}

#[test]
fn results_land_beside_the_input() {
    let photo = p("/f/capa.png");
    let out = |action: Action| names(&outputs(&action, &photo));
    assert_eq!(out(Action::To(Format::Webp)), ["/f/capa.webp"]);
    assert_eq!(out(Action::To(Format::Jpeg)), ["/f/capa.jpg"]);
    assert_eq!(out(Action::To(Format::Pdf)), ["/f/capa.pdf"]);
    assert_eq!(names(&outputs(&Action::Compress1920, &p("/f/x.jpg"))), ["/f/x-1920.jpg"]);
    assert_eq!(names(&outputs(&Action::Compress1920, &p("/f/x.heic"))), ["/f/x-1920.jpg"]);
    assert_eq!(out(Action::WebpLossless), ["/f/capa-lossless.webp"]);
    assert_eq!(out(Action::Thumb256), ["/f/capa-256.png"]);
    assert_eq!(out(Action::WhiteBorder), ["/f/capa-border.png"]);
    assert_eq!(out(Action::AdFormats), ["/f/capa-1x1.jpg", "/f/capa-4x5.jpg", "/f/capa-9x16.jpg"]);
    assert_eq!(names(&outputs(&Action::AdFormats, &p("/f/v.mov"))), ["/f/v-1x1.mp4", "/f/v-4x5.mp4", "/f/v-9x16.mp4"]);
    assert_eq!(out(Action::Upscale(2)), ["/f/capa-2x.png"]);
    assert_eq!(names(&outputs(&Action::Upscale(2), &p("/f/v.mkv"))), ["/f/v-2x.mp4"]);
    assert_eq!(out(Action::RemoveBackground), ["/f/capa-no-background.png"]);
    assert_eq!(out(Action::OptimizeLossless), ["/f/capa.png"]);
    assert_eq!(out(Action::StripMetadata), ["/f/capa.png"]);
    assert!(out(Action::CopyText).is_empty());
    let video = p("/f/aula.mkv");
    assert_eq!(names(&outputs(&Action::VideoCompress, &video)), ["/f/aula-compressed.mp4"]);
    assert_eq!(names(&outputs(&Action::VideoProxy, &video)), ["/f/aula-proxy.mp4"]);
    assert_eq!(names(&outputs(&Action::Transcribe, &video)), ["/f/aula.txt", "/f/aula.srt"]);
    assert_eq!(names(&outputs(&Action::Normalize, &p("/f/s.mp3"))), ["/f/s-normalized.flac"]);
    let pdf = p("/f/livro.pdf");
    assert_eq!(names(&outputs(&Action::To(Format::PngPages), &pdf)), ["/f/livro (pages)"]);
    assert_eq!(names(&outputs(&Action::To(Format::Cbz), &pdf)), ["/f/livro.cbz"]);
    assert_eq!(names(&outputs(&Action::PdfExtract("1 -3,7".into()), &pdf)), ["/f/livro (p. 1-3, 7).pdf"]);
    // Nothing typed reaches the name: never a "/" that would lead elsewhere.
    assert_eq!(names(&outputs(&Action::PdfExtract("1/../../x".into()), &pdf)), ["/f/livro (p. pages).pdf"]);
    let many = [p("/f/a.png"), p("/f/b.jpg")];
    assert_eq!(merged_output(&Action::To(Format::Pdf), &many), Some(p("/f/Images.pdf")));
    assert_eq!(merged_output(&Action::PdfMerge, &[p("/f/a.pdf"), p("/f/b.pdf")]), Some(p("/f/Merged PDFs.pdf")));
    assert_eq!(merged_output(&Action::To(Format::Pdf), &many[..1]), None);
}

#[test]
fn percent_handles_multibyte_prefixes() {
    assert_eq!(percent("café 50%"), Some(50.0));
    assert_eq!(percent("日本語 100%"), Some(100.0));
    assert_eq!(percent("progresso — 12,5%"), Some(12.5));
    assert_eq!(percent("é12.5%"), Some(12.5));
    assert_eq!(percent("sem número%"), None);
}

#[test]
fn page_ranges_parse_or_refuse() {
    assert_eq!(pages("1-3, 7"), Some(vec![1..=3, 7..=7]));
    assert_eq!(pages(" 2 ").map(|ranges| ranges.len()), Some(1));
    assert_eq!(pages(" 2 ").unwrap()[0], 2..=2);
    assert_eq!(pages("0"), None);
    assert_eq!(pages("3-1"), None);
    assert_eq!(pages("a"), None);
    assert_eq!(pages(""), None);
    // Each page is an argument: never a billion of them.
    assert_eq!(pages("1-999999999"), None);
    assert_eq!(pages("1-10000").map(|ranges| ranges.len()), Some(1));
    assert_eq!(pages("1-5000, 1-5001"), None);
}

#[test]
fn progress_lines_parse() {
    assert_eq!(ffmpeg_out_time("out_time_us=1500000"), Some(1_500_000));
    assert_eq!(ffmpeg_out_time("out_time=00:01:02.250000"), Some(62_250_000));
    assert_eq!(ffmpeg_out_time("frame=12"), None);
    assert_eq!(percent("[upscayl] 12,34%"), Some(12.34));
    assert_eq!(percent("5.5%"), Some(5.5));
    assert_eq!(percent("sem número"), None);
    assert_eq!(percent("250%"), None);
    assert_eq!(transcreve_at("[transcreve] at 01:46:09 of 02:33:16"), Some((6369, 9196)));
    assert_eq!(transcreve_at("at 46:09 of 1:00:00 (77%)"), Some((2769, 3600)));
    assert_eq!(transcreve_at("nada"), None);
    // "at" inside a word is not the marker.
    assert_eq!(transcreve_at("Writing format at 00:10:00 of 00:20:00"), Some((600, 1200)));
    assert_eq!(transcreve_at("repeat 3 of 5"), None);
}

fn fake_tools(dir: &Path) -> Tools {
    let mut tools = Tools::system();
    tools.magick = dir.join("magick");
    tools.avifenc = dir.join("avifenc");
    tools
}

#[test]
fn steps_name_their_programs_and_limit_threads() {
    let tools = fake_tools(Path::new("/bin-falso"));
    let one = steps(&Action::To(Format::Jpeg), &[p("/s/0.png")], &[p("/s/0.jpg")], &tools);
    assert_eq!(one.len(), 1);
    let argv: Vec<String> = one[0].argv.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(argv[..4], ["/bin-falso/magick", "-limit", "thread", "4"]);
    assert_eq!(argv[4], "/s/0.png[0]");
    assert_eq!(argv.last().unwrap(), "/s/0.jpg");
    let merge = steps(&Action::To(Format::Pdf), &[p("/s/0.png"), p("/s/1.jpg")], &[p("/s/0.pdf")], &tools);
    let argv: Vec<String> = merge[0].argv.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    assert!(argv.contains(&"/s/0.png[0]".into()) && argv.contains(&"/s/1.jpg[0]".into()));
    // A JPEG goes straight to avifenc; anything else through a PNG first.
    assert_eq!(steps(&Action::To(Format::Avif), &[p("/s/0.jpg")], &[p("/s/0.avif")], &tools).len(), 1);
    let heic = steps(&Action::To(Format::Avif), &[p("/s/0.heic")], &[p("/s/0.avif")], &tools);
    assert_eq!(heic.len(), 2);
    assert_eq!(heic[1].argv[0], tools.avifenc.as_os_str());
    // Not made: an empty list, which the runner reports.
    assert!(steps(&Action::RemoveBackground, &[p("/s/0.mp4")], &[p("/s/0.png")], &tools).is_empty());
    assert_eq!(Tools::missing(&one), Some("magick".into()));
}

/// A folder of its own and a trash beside it, both gone at the end.
pub(super) struct Fixture {
    pub(super) root: tempfile::TempDir,
}

impl Fixture {
    pub(super) fn new() -> Self {
        Self { root: tempfile::Builder::new().prefix("quack-acoes-").tempdir().unwrap() }
    }

    pub(super) fn dir(&self) -> PathBuf {
        let dir = self.root.path().join("folder");
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(super) fn trash(&self) -> TrashDirs {
        TrashDirs::at(self.root.path().join("Trash"))
    }

    /// A small picture with a gradient, as a binary PPM any reader takes.
    pub(super) fn picture(&self, name: &str, width: u32, height: u32) -> PathBuf {
        let mut bytes = format!("P6\n{width} {height}\n255\n").into_bytes();
        for y in 0..height {
            for x in 0..width {
                bytes.extend([(x * 255 / width.max(1)) as u8, (y * 255 / height.max(1)) as u8, 128]);
            }
        }
        let path = self.dir().join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    pub(super) fn listing(&self) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(self.dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }
}

/// The machine has ImageMagick and avifenc; otherwise the real runs are skipped.
fn real_tools() -> Option<Tools> {
    let tools = Tools::system();
    let ok = [&tools.magick, &tools.avifenc].iter().all(|program| super::executable(program));
    if !ok {
        eprintln!("no magick/avifenc: real conversions skipped");
    }
    ok.then_some(tools)
}

pub(super) fn run(action: Action, inputs: &[PathBuf], policy: ConflictPolicy, tools: &Tools, trash: &TrashDirs) -> Result<OpOutcome, OpFailure> {
    execute(&action, inputs, policy, tools, trash, &|| false, &mut |_| {})
}

/// Page objects in a PDF ("/Type /Page", not "/Type /Pages").
pub(super) fn pdf_pages(path: &Path) -> usize {
    let text = String::from_utf8_lossy(&fs::read(path).unwrap()).replace("/Type/", "/Type /");
    text.match_indices("/Type /Page").filter(|(at, found)| !text[at + found.len()..].starts_with('s')).count()
}

pub(super) fn starts_with(path: &Path, offset: usize, magic: &[u8]) -> bool {
    let bytes = fs::read(path).unwrap();
    bytes.len() > offset + magic.len() && &bytes[offset..offset + magic.len()] == magic
}

#[test]
fn pictures_convert_for_real_into_each_format() {
    let Some(tools) = real_tools() else { return };
    let fx = Fixture::new();
    let capa = fx.picture("capa [1].ppm", 24, 16);
    let mut progress = Vec::new();
    for (format, offset, magic) in [
        (Format::Png, 0, &b"\x89PNG"[..]),
        (Format::Jpeg, 0, &b"\xff\xd8\xff"[..]),
        (Format::Webp, 8, &b"WEBP"[..]),
        (Format::Avif, 4, &b"ftyp"[..]),
        (Format::Pdf, 0, &b"%PDF"[..]),
    ] {
        let outcome = execute(&Action::To(format), std::slice::from_ref(&capa), ConflictPolicy::Ask, &tools, &fx.trash(), &|| false, &mut |p| {
            progress.push((p.item, p.items, p.bytes_done, p.bytes_total))
        })
        .unwrap();
        assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()), "{format:?}");
        let out = capa.with_extension(format.ext());
        assert!(starts_with(&out, offset, magic), "{format:?}: {}", out.display());
        assert_eq!(outcome.undo, vec![UndoAction::TrashCreated(out)]);
    }
    // From a PNG, AVIF goes straight through avifenc.
    let png = capa.with_extension("png");
    fs::rename(capa.with_extension("avif"), fx.dir().join("antes.avif")).unwrap();
    let outcome = run(Action::To(Format::Avif), &[png], ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.completed, 1, "{:?}", outcome.failed);
    assert!(progress.iter().all(|&(item, items, done, total)| item == 0 && items == 1 && done <= total));
    assert!(progress.iter().any(|&(_, _, done, total)| done == total && total > 1));
    // No working folder is left behind.
    assert!(fx.listing().iter().all(|name| !name.starts_with(".quack-acao")), "{:?}", fx.listing());
}

#[test]
fn many_pictures_join_in_one_pdf_and_the_batch_reports_each() {
    let Some(tools) = real_tools() else { return };
    let fx = Fixture::new();
    let inputs: Vec<PathBuf> = (1..=3).map(|n| fx.picture(&format!("{n}.ppm"), 8 * n, 8)).collect();
    let outcome = run(Action::To(Format::Pdf), &inputs, ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    let joined = fx.dir().join("Images.pdf");
    assert_eq!(outcome.undo, vec![UndoAction::TrashCreated(joined.clone())]);
    assert_eq!(pdf_pages(&joined), 3);

    let mut seen = Vec::new();
    let outcome = execute(&Action::To(Format::Webp), &inputs, ConflictPolicy::Ask, &tools, &fx.trash(), &|| false, &mut |p| {
        seen.push((p.item, p.items, p.current.file_name().unwrap().to_string_lossy().into_owned()))
    })
    .unwrap();
    assert_eq!(outcome.completed, 3);
    seen.dedup_by_key(|(item, _, _)| *item);
    assert_eq!(seen, vec![(0, 3, "1.ppm".into()), (1, 3, "2.ppm".into()), (2, 3, "3.ppm".into())]);
}

#[test]
fn undo_sends_the_results_to_the_trash_and_keeps_the_originals() {
    let Some(tools) = real_tools() else { return };
    let fx = Fixture::new();
    let inputs = [fx.picture("a.ppm", 6, 6), fx.picture("b.ppm", 6, 6)];
    let trash = fx.trash();
    let outcome = run(Action::To(Format::Webp), &inputs, ConflictPolicy::Ask, &tools, &trash).unwrap();
    assert_eq!(fx.listing(), ["a.ppm", "a.webp", "b.ppm", "b.webp"]);
    assert!(apply_undo_in(&outcome.undo, &trash).is_empty());
    assert_eq!(fx.listing(), ["a.ppm", "b.ppm"]);
    let mut trashed: Vec<String> =
        fs::read_dir(&trash.files).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    trashed.sort();
    assert_eq!(trashed, ["a.webp", "b.webp"]);
}

#[test]
fn results_that_exist_ask_keep_both_replace_or_skip() {
    let Some(tools) = real_tools() else { return };
    let fx = Fixture::new();
    let input = fx.picture("x.ppm", 6, 6);
    let old = fx.dir().join("x.png");
    fs::write(&old, b"antigo").unwrap();
    let trash = fx.trash();
    let action = Action::To(Format::Png);

    match run(action.clone(), std::slice::from_ref(&input), ConflictPolicy::Ask, &tools, &trash) {
        Err(OpFailure::NeedsDecision(found)) => {
            assert_eq!(found.len(), 1);
            assert_eq!((found[0].source.clone(), found[0].target.clone()), (input.clone(), old.clone()));
        }
        other => panic!("esperava a pergunta: {other:?}"),
    }
    assert_eq!(fs::read(&old).unwrap(), b"antigo");

    let skipped = run(action.clone(), std::slice::from_ref(&input), ConflictPolicy::Skip, &tools, &trash).unwrap();
    assert_eq!((skipped.completed, skipped.skipped), (0, 1));

    let both = run(action.clone(), std::slice::from_ref(&input), ConflictPolicy::KeepBoth, &tools, &trash).unwrap();
    assert_eq!(both.undo, vec![UndoAction::TrashCreated(fx.dir().join("x 2.png"))]);
    assert_eq!(fs::read(&old).unwrap(), b"antigo");

    let replaced = run(action, &[input], ConflictPolicy::Replace, &tools, &trash).unwrap();
    assert!(starts_with(&old, 0, b"\x89PNG"));
    assert!(matches!(&replaced.undo[..], [UndoAction::RestoreTrash(_), UndoAction::TrashCreated(path)] if *path == old));
    // Undo puts the replaced file back where the result was.
    assert!(apply_undo_in(&replaced.undo, &trash).is_empty());
    assert_eq!(fs::read(&old).unwrap(), b"antigo");
}

#[test]
fn one_batch_never_replaces_its_own_results() {
    let Some(tools) = real_tools() else { return };
    let fx = Fixture::new();
    let first = fx.picture("a.ppm", 6, 6);
    let second = fx.dir().join("a.pgm");
    fs::write(&second, b"P5\n2 2\n255\n\x00\x40\x80\xff").unwrap();
    let outcome = run(Action::To(Format::Webp), &[first, second], ConflictPolicy::Replace, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.completed, 2);
    assert!(outcome.undo.iter().all(|undo| matches!(undo, UndoAction::TrashCreated(_))));
    assert_eq!(fx.listing(), ["a 2.webp", "a.pgm", "a.ppm", "a.webp"]);
}

#[test]
fn what_is_not_made_yet_or_lacks_a_program_fails_clean() {
    let fx = Fixture::new();
    let video = fx.dir().join("v.mp4");
    fs::write(&video, b"nada").unwrap();
    // Said at once, before asking about the result already there.
    fs::write(fx.dir().join("v-no-background.png"), b"velho").unwrap();
    match run(Action::RemoveBackground, std::slice::from_ref(&video), ConflictPolicy::Ask, &Tools::system(), &fx.trash()) {
        Err(OpFailure::Failed(message)) => assert_eq!(message, "Not available yet"),
        other => panic!("esperava a falha: {other:?}"),
    }
    fs::remove_file(fx.dir().join("v-no-background.png")).unwrap();

    let picture = fx.picture("p.ppm", 4, 4);
    let tools = fake_tools(&fx.root.path().join("nenhum"));
    // Also said at once, never after a question about what exists.
    fs::write(fx.dir().join("p.jpg"), b"velho").unwrap();
    match run(Action::To(Format::Jpeg), std::slice::from_ref(&picture), ConflictPolicy::Ask, &tools, &fx.trash()) {
        Err(OpFailure::Failed(message)) => assert_eq!(message, "magick is not installed"),
        other => panic!("esperava a falha: {other:?}"),
    }
    assert_eq!(fx.listing(), ["p.jpg", "p.ppm", "v.mp4"]);
}

#[test]
fn a_program_that_fails_leaves_nothing_and_says_why() {
    let fx = Fixture::new();
    let bin = fx.root.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let magick = bin.join("magick");
    // Writes half a result, then fails.
    fs::write(&magick, "#!/bin/sh\nfor last; do :; done\necho meio > \"$last\"\necho 'magick: imagem quebrada' >&2\nexit 1\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&magick, fs::Permissions::from_mode(0o755)).unwrap();
    let picture = fx.picture("q.ppm", 4, 4);
    let outcome = run(Action::To(Format::Png), std::slice::from_ref(&picture), ConflictPolicy::Ask, &fake_tools(&bin), &fx.trash()).unwrap();
    assert_eq!(outcome.failed, vec![(picture, "magick: magick: imagem quebrada".to_string())]);
    assert_eq!(fx.listing(), ["q.ppm"]);
}

#[test]
fn a_step_hands_over_each_line_of_both_streams() {
    let fx = Fixture::new();
    let step = Step {
        argv: ["/bin/sh", "-c", "printf 'um\\rdois\\ntr'; printf 'es\\n' ; echo erro >&2"].iter().map(Into::into).collect(),
        meter: Meter::Whole,
    };
    let mut lines = Vec::new();
    run_step(&step, fx.root.path(), &|| false, &mut |line| lines.push(line.to_string())).unwrap();
    lines.sort();
    assert_eq!(lines, ["dois", "erro", "tres", "um"]);
}

#[test]
fn cancel_kills_the_whole_group_and_returns_at_once() {
    let fx = Fixture::new();
    let pid_file = fx.root.path().join("filho.pid");
    let script = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
    let step = Step { argv: ["/bin/sh", "-c", &script].iter().map(Into::into).collect(), meter: Meter::Whole };
    let start = Instant::now();
    let result = run_step(&step, fx.root.path(), &|| start.elapsed() > Duration::from_millis(300), &mut |_| {});
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
    assert!(start.elapsed() < Duration::from_secs(3));
    let pid = fs::read_to_string(&pid_file).unwrap();
    let alive = |pid: &str| {
        fs::read_to_string(format!("/proc/{}/stat", pid.trim()))
            .is_ok_and(|stat| !stat.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'))
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while alive(&pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(&pid), "the group's sleep is still alive");
}

#[test]
fn a_picture_already_in_the_format_is_left_alone_in_a_mixed_selection() {
    let Some(tools) = real_tools() else { return };
    let fx = Fixture::new();
    let png = fx.picture("a.ppm", 6, 6);
    let png = {
        let out = run(Action::To(Format::Png), &[png], ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
        assert_eq!(out.completed, 1);
        fx.dir().join("a.png")
    };
    let jpeg = fx.dir().join("b.jpg");
    fs::write(&jpeg, b"nao toque").unwrap();
    assert!(conflicts(&Action::To(Format::Jpeg), &[png.clone(), jpeg.clone()]).is_empty());
    let outcome = run(Action::To(Format::Jpeg), &[png, jpeg.clone()], ConflictPolicy::Replace, &tools, &fx.trash()).unwrap();
    assert_eq!((outcome.completed, outcome.skipped), (1, 1));
    assert_eq!(fs::read(&jpeg).unwrap(), b"nao toque");
    assert!(starts_with(&fx.dir().join("a.jpg"), 0, b"\xff\xd8"));
    assert!(!fx.trash().files.exists() || fs::read_dir(&fx.trash().files).unwrap().next().is_none());
}

#[test]
fn a_folder_with_a_percent_in_its_name_converts() {
    let Some(tools) = real_tools() else { return };
    let fx = Fixture::new();
    let dir = fx.dir().join("50%off %d");
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("x%03d.ppm");
    fs::copy(fx.picture("x.ppm", 6, 6), &input).unwrap();
    for format in [Format::Webp, Format::Png, Format::Avif] {
        let outcome = run(Action::To(format), std::slice::from_ref(&input), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
        assert_eq!(outcome.completed, 1, "{format:?}: {:?}", outcome.failed);
        assert!(input.with_extension(format.ext()).is_file(), "{format:?}");
    }
}

#[test]
fn skip_never_skips_what_the_same_run_made() {
    let Some(tools) = real_tools() else { return };
    let fx = Fixture::new();
    let first = fx.picture("a.ppm", 6, 6);
    let second = fx.dir().join("a.pgm");
    fs::write(&second, b"P5\n2 2\n255\n\x00\x40\x80\xff").unwrap();
    let outcome = run(Action::To(Format::Png), &[first, second], ConflictPolicy::Skip, &tools, &fx.trash()).unwrap();
    assert_eq!((outcome.completed, outcome.skipped), (2, 0));
    assert_eq!(fx.listing(), ["a 2.png", "a.pgm", "a.png", "a.ppm"]);
}

#[test]
fn working_folders_left_by_a_dead_quack_are_swept_and_live_ones_kept() {
    let Some(tools) = real_tools() else { return };
    let fx = Fixture::new();
    let input = fx.picture("x.ppm", 6, 6);
    let old = std::time::SystemTime::now() - Duration::from_secs(300);
    let age = |path: &Path| fs::File::open(path).unwrap().set_modified(old).unwrap();
    // Left by a Quack that died: no one holds its lock.
    let dead = fx.dir().join(".quack-acao-morto");
    fs::create_dir_all(dead.join(".entrada")).unwrap();
    std::os::unix::fs::symlink(&input, dead.join(".entrada/0.ppm")).unwrap();
    fs::write(dead.join(".trava"), b"").unwrap();
    age(&dead);
    // Another run still working: its lock is held.
    let (live, _lock) = super::run::stage_in(&fx.dir()).unwrap();
    age(live.path());
    let outcome = run(Action::To(Format::Png), std::slice::from_ref(&input), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.completed, 1);
    assert!(!dead.exists(), "what a dead Quack left behind goes away");
    assert!(input.is_file(), "a entrada apontada pelo link continua");
    assert!(live.path().is_dir(), "another Quack's work stays");
}
