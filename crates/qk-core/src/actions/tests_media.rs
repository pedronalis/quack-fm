//! The actions of pictures, videos, sounds and PDFs, run for real on tiny
//! files made here. Each test is skipped when this machine lacks a program.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::tests::{pdf_pages, run, starts_with, Fixture};
use super::*;
use crate::ops::{apply_undo_in, ConflictPolicy, OpFailure, UndoAction};

/// The programs are all here; otherwise says which is not and skips.
fn have(programs: &[&Path]) -> bool {
    let missing: Vec<_> = programs.iter().filter(|program| !super::executable(program)).collect();
    if !missing.is_empty() {
        eprintln!("missing {missing:?}: test skipped");
    }
    missing.is_empty()
}

/// Runs a program (under nice, as the actions do) and gives what it wrote.
fn output(argv: &[&dyn AsRef<OsStr>]) -> String {
    let step = Step { argv: argv.iter().map(|arg| arg.as_ref().to_os_string()).collect(), meter: Meter::Whole };
    let mut text = String::new();
    run_step(&step, Path::new("/"), &|| false, &mut |line| {
        text.push_str(line);
        text.push('\n');
    })
    .unwrap_or_else(|err| panic!("{:?}: {err}", step.argv));
    text
}

/// A test video: colour bars and a tone, `seconds` long.
fn video(tools: &Tools, path: &Path, size: &str, seconds: f32) {
    let picture = format!("testsrc=size={size}:rate=10:duration={seconds}");
    let sound = format!("sine=frequency=440:duration={seconds}");
    output(&[
        &tools.ffmpeg, &"-v", &"error", &"-f", &"lavfi", &"-i", &picture, &"-f", &"lavfi", &"-i", &sound,
        &"-shortest", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-pix_fmt", &"yuv420p", &"-c:a", &"aac",
        &"-metadata", &"title=Segredo", &path,
    ]);
}

/// A test sound: a tone, with a title to strip.
fn sound(tools: &Tools, path: &Path) {
    output(&[
        &tools.ffmpeg, &"-v", &"error", &"-f", &"lavfi", &"-i", &"sine=frequency=330:duration=1", &"-metadata",
        &"title=Segredo", &path,
    ]);
}

/// A PDF of `pages` pictures.
fn pdf(fx: &Fixture, name: &str, pages: u32) -> PathBuf {
    let pictures: Vec<PathBuf> = (1..=pages).map(|n| fx.picture(&format!(".{name}-{n}.ppm"), 20 + n, 30)).collect();
    let out = fx.dir().join(name);
    let magick = magick_path();
    let mut argv: Vec<&dyn AsRef<OsStr>> = vec![&magick];
    argv.extend(pictures.iter().map(|path| path as &dyn AsRef<OsStr>));
    argv.push(&out);
    output(&argv);
    pictures.iter().for_each(|path| fs::remove_file(path).unwrap());
    out
}

/// "WxH" of a picture's first frame. `identify` and `compare` are programs of
/// their own: ImageMagick 6 has no `magick` to run them through.
fn size(path: &Path) -> String {
    let mut first = path.as_os_str().to_os_string();
    first.push("[0]");
    output(&[&which("identify"), &"-format", &"%wx%h", &first]).trim().to_string()
}

/// Each stream as "codec,kind[,width,height]".
fn streams(tools: &Tools, path: &Path) -> Vec<String> {
    let text = output(&[
        &tools.ffprobe, &"-v", &"error", &"-show_entries", &"stream=codec_name,codec_type,width,height", &"-of",
        &"csv=p=0", &path,
    ]);
    text.lines().map(|line| line.trim_end_matches(',').to_string()).filter(|line| !line.is_empty()).collect()
}

/// A tag as exiftool reads it ("" when there is none).
fn tag(tools: &Tools, path: &Path, name: &str) -> String {
    output(&[&tools.exiftool, &"-s3", &format!("-{name}"), &path]).trim().to_string()
}

/// Pixels that differ between two pictures (0: the same picture).
fn differing_pixels(a: &Path, b: &Path) -> String {
    let step = Step { argv: super::os(&[&which("compare"), &"-metric", &"AE", &a, &b, &"null:"]), meter: Meter::Whole };
    let mut text = String::new();
    // compare exits 1 when the pictures differ: what it says is the answer.
    let _ = run_step(&step, Path::new("/"), &|| false, &mut |line| text.push_str(line));
    text.split_whitespace().next().unwrap_or("").to_string()
}

fn done(action: Action, input: &Path, tools: &Tools, fx: &Fixture) -> Vec<UndoAction> {
    let outcome = run(action.clone(), &[input.to_path_buf()], ConflictPolicy::Ask, tools, &fx.trash()).unwrap();
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()), "{action:?}");
    outcome.undo
}

#[test]
fn page_counts_and_plain_reasons_parse() {
    assert_eq!(count_done("Page 3"), Some(2));
    assert_eq!(count_done("3 12 0/page-03.png"), Some(3));
    assert_eq!(count_done("frame=40"), Some(40));
    assert_eq!(count_done("Processing pages 1 through 3."), None);
    assert_eq!(count_done("12 3 x"), None);
    let argv = |args: &[&str]| args.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
    let sound = argv(&["ffmpeg", "-map", "0:a:0"]);
    assert_eq!(explain("Stream map '' matches no streams.", &sound), Some("The file has no audio"));
    assert_eq!(explain("Stream map '' matches no streams.", &argv(&["ffmpeg", "-map", "0:V:0"])), Some("The file has no video"));
    assert_eq!(explain("zip error: Nothing to do! (0.cbz)", &[]), Some("The PDF has no images for the CBZ"));
    assert_eq!(explain("magick: corrupt", &sound), None);
    // Stripping a sound maps every audio stream ("0:a").
    assert_eq!(explain("Stream map '' matches no streams.", &argv(&["ffmpeg", "-map", "0:a"])), Some("The file has no audio"));
    assert_eq!(explain("Internal Error: Illegal pageNo: 7(3)", &[]), Some("The PDF does not have all those pages"));
    assert_eq!(refuse(&Action::StripMetadata, Path::new("/i/a.bmp")).as_deref(), Some("exiftool can't write metadata to BMP"));
    assert_eq!(refuse(&Action::StripMetadata, Path::new("/i/a.heic")), None);
    assert_eq!(refuse(&Action::StripMetadata, Path::new("/s/a.flac")), None);
    assert_eq!(refuse(&Action::StripMetadata, Path::new("/v/a.MKV")).as_deref(), Some("exiftool can't write metadata to MKV"));
    assert_eq!(refuse(&Action::StripMetadata, Path::new("/v/a.mov")), None);
    assert_eq!(refuse(&Action::PdfExtract("x".into()), Path::new("/a.pdf")).as_deref(), Some("Invalid pages"));
    assert_eq!(folders(&Action::To(Format::PngPages), &[PathBuf::from("0")]), [PathBuf::from("0")]);
    assert_eq!(folders(&Action::To(Format::Cbz), &[PathBuf::from("0.cbz")]), [PathBuf::from("pages")]);
}

#[test]
fn picture_adjustments_make_their_sizes() {
    let tools = Tools::system();
    if !have(&[&tools.magick]) {
        return;
    }
    let fx = Fixture::new();
    let big = fx.picture("grande.ppm", 2400, 1200);
    done(Action::Compress1920, &big, &tools, &fx);
    assert_eq!(size(&fx.dir().join("grande-1920.jpg")), "1920x960");

    let small = fx.picture("foto.ppm", 60, 40);
    done(Action::Compress1920, &small, &tools, &fx);
    assert_eq!(size(&fx.dir().join("foto-1920.jpg")), "60x40", "never upscales");

    done(Action::WebpLossless, &small, &tools, &fx);
    let lossless = fx.dir().join("foto-lossless.webp");
    assert!(starts_with(&lossless, 8, b"WEBP"));
    assert_eq!(differing_pixels(&small, &lossless), "0");

    done(Action::Thumb256, &small, &tools, &fx);
    assert_eq!(size(&fx.dir().join("foto-256.png")), "256x256");

    done(Action::WhiteBorder, &small, &tools, &fx);
    assert_eq!(size(&fx.dir().join("foto-border.png")), "100x80");

    let undo = done(Action::AdFormats, &small, &tools, &fx);
    assert_eq!(undo.len(), 3);
    for (suffix, expected) in [("1x1", "1080x1080"), ("4x5", "1080x1350"), ("9x16", "1080x1920")] {
        let out = fx.dir().join(format!("foto-{suffix}.jpg"));
        assert!(starts_with(&out, 0, b"\xff\xd8"), "{suffix}");
        assert_eq!(size(&out), expected, "{suffix}");
    }
}

#[test]
fn optimizing_in_place_keeps_every_pixel_and_undo_brings_the_original_back_byte_for_byte() {
    let tools = Tools::system();
    if !have(&[&tools.magick, &tools.jpegoptim, &tools.oxipng, &tools.cp]) {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    let trash = fx.trash();
    let source = fx.picture("origem.ppm", 90, 60);
    for (name, quality) in [("foto.jpg", "95"), ("tela.png", "100")] {
        let path = fx.dir().join(name);
        output(&[&tools.magick, &source, &"-quality", &quality, &path]);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let original = fs::read(&path).unwrap();
        let reference = fx.dir().join(format!("{name}.antes.png"));
        output(&[&tools.magick, &path, &reference]);

        let undo = done(Action::OptimizeLossless, &path, &tools, &fx);
        assert!(matches!(&undo[..], [UndoAction::RestoreTrash(_), UndoAction::TrashCreated(made)] if *made == path), "{undo:?}");
        assert_eq!(differing_pixels(&reference, &path), "0", "{name}: lossless");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640, "{name}: permissions");
        // The original waits in the trash.
        assert!(fs::read_dir(&trash.files).unwrap().any(|entry| entry.unwrap().path().file_name() == path.file_name()));

        assert!(apply_undo_in(&undo, &trash).is_empty());
        assert_eq!(fs::read(&path).unwrap(), original, "{name}: the original comes back byte for byte");
    }
    assert!(fx.listing().iter().all(|name| !name.starts_with(".quack-acao")));
}

#[test]
fn stripping_a_picture_keeps_its_turn_and_undo_brings_the_metadata_back() {
    let tools = Tools::system();
    if !have(&[&tools.magick, &tools.exiftool]) {
        return;
    }
    let fx = Fixture::new();
    let path = fx.dir().join("viagem.jpg");
    output(&[&tools.magick, &fx.picture("v.ppm", 40, 30), &path]);
    output(&[
        &tools.exiftool, &"-q", &"-overwrite_original", &"-Make=Câmera", &"-GPSLatitude=23.5", &"-GPSLatitudeRef=S",
        &"-Orientation#=6", &path,
    ]);
    let original = fs::read(&path).unwrap();
    // Its Quack tags stay; where it was downloaded from is metadata and goes.
    let notes = xattr::set(&path, "user.quack-tags", b"t1").is_ok() && xattr::set(&path, "user.xdg.origin.url", b"https://x").is_ok();
    let undo = done(Action::StripMetadata, &path, &tools, &fx);
    if notes {
        assert_eq!(xattr::get(&path, "user.quack-tags").unwrap().as_deref(), Some(&b"t1"[..]));
        assert_eq!(xattr::get(&path, "user.xdg.origin.url").unwrap(), None);
    } else {
        eprintln!("no user.* xattr here: ratings not checked");
    }
    assert_eq!(tag(&tools, &path, "Make"), "");
    assert_eq!(tag(&tools, &path, "GPSLatitude"), "");
    assert_eq!(tag(&tools, &path, "Orientation"), "Rotate 90 CW", "the photo stays upright");
    assert!(apply_undo_in(&undo, &fx.trash()).is_empty());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(tag(&tools, &path, "Make"), "Câmera");
}

#[test]
fn videos_convert_compress_and_make_ad_sizes() {
    let tools = Tools::system();
    if !have(&[&tools.ffmpeg, &tools.ffprobe]) {
        return;
    }
    let fx = Fixture::new();
    let clip = fx.dir().join("clipe.mkv");
    video(&tools, &clip, "64x48", 1.0);

    let mut seen = Vec::new();
    let outcome = execute(&Action::To(Format::Mp4), std::slice::from_ref(&clip), ConflictPolicy::Ask, &tools, &fx.trash(), &|| false, &mut |p| {
        seen.push((p.bytes_done, p.bytes_total))
    })
    .unwrap();
    assert_eq!(outcome.completed, 1, "{:?}", outcome.failed);
    assert_eq!(streams(&tools, &fx.dir().join("clipe.mp4")), ["h264,video,64,48", "aac,audio"]);
    assert!(seen.last().is_some_and(|(done, total)| done == total && *total > 0));

    done(Action::To(Format::Gif), &clip, &tools, &fx);
    assert_eq!(streams(&tools, &fx.dir().join("clipe.gif")), ["gif,video,64,48"]);

    for (format, codec) in [(Format::Mp3, "mp3,audio"), (Format::Flac, "flac,audio"), (Format::Ogg, "vorbis,audio")] {
        done(Action::To(format), &clip, &tools, &fx);
        assert_eq!(streams(&tools, &clip.with_extension(format.ext())), [codec], "{format:?}");
    }

    done(Action::VideoCompress, &clip, &tools, &fx);
    assert_eq!(streams(&tools, &fx.dir().join("clipe-compressed.mp4")), ["h264,video,64,48", "aac,audio"]);

    let undo = done(Action::AdFormats, &clip, &tools, &fx);
    assert_eq!(undo.len(), 3);
    for (suffix, size) in [("1x1", "1080,1080"), ("4x5", "1080,1350"), ("9x16", "1080,1920")] {
        let out = fx.dir().join(format!("clipe-{suffix}.mp4"));
        assert_eq!(streams(&tools, &out), [format!("h264,video,{size}"), "aac,audio".into()], "{suffix}");
    }

    // A tall video comes down to 720 lines; a short one stays as it is.
    let tall = fx.dir().join("alto.mp4");
    video(&tools, &tall, "406x1080", 0.5);
    done(Action::VideoProxy, &tall, &tools, &fx);
    assert_eq!(streams(&tools, &fx.dir().join("alto-proxy.mp4")), ["h264,video,270,720", "aac,audio"]);
    done(Action::VideoProxy, &clip, &tools, &fx);
    assert_eq!(streams(&tools, &fx.dir().join("clipe-proxy.mp4")), ["h264,video,64,48", "aac,audio"]);
}

#[test]
fn a_silent_video_says_it_has_no_sound() {
    let tools = Tools::system();
    if !have(&[&tools.ffmpeg, &tools.ffprobe]) {
        return;
    }
    let fx = Fixture::new();
    let mute = fx.dir().join("mudo.mp4");
    output(&[&tools.ffmpeg, &"-v", &"error", &"-f", &"lavfi", &"-i", &"testsrc=size=32x32:rate=5:duration=1", &mute]);
    let outcome = run(Action::To(Format::Mp3), std::slice::from_ref(&mute), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.failed, vec![(mute, "The file has no audio".to_string())]);
    assert!(!fx.dir().join("mudo.mp3").exists());
}

#[test]
fn stripping_a_video_works_in_mp4_and_refuses_mkv() {
    let tools = Tools::system();
    if !have(&[&tools.ffmpeg, &tools.exiftool]) {
        return;
    }
    let fx = Fixture::new();
    let mp4 = fx.dir().join("filme.mp4");
    video(&tools, &mp4, "32x32", 0.5);
    assert_eq!(tag(&tools, &mp4, "Title"), "Segredo");
    let original = fs::read(&mp4).unwrap();
    let undo = done(Action::StripMetadata, &mp4, &tools, &fx);
    assert_eq!(tag(&tools, &mp4, "Title"), "");
    assert!(apply_undo_in(&undo, &fx.trash()).is_empty());
    assert_eq!(fs::read(&mp4).unwrap(), original);

    let mkv = fx.dir().join("filme.mkv");
    fs::write(&mkv, b"qualquer").unwrap();
    match run(Action::StripMetadata, std::slice::from_ref(&mkv), ConflictPolicy::Ask, &tools, &fx.trash()) {
        Err(OpFailure::Failed(message)) => assert_eq!(message, "exiftool can't write metadata to MKV"),
        other => panic!("esperava a recusa: {other:?}"),
    }
    assert_eq!(fs::read(&mkv).unwrap(), b"qualquer");
}

#[test]
fn sounds_convert_normalize_and_lose_their_tags() {
    let tools = Tools::system();
    if !have(&[&tools.ffmpeg, &tools.ffprobe]) {
        return;
    }
    let fx = Fixture::new();
    let wav = fx.dir().join("tom.wav");
    sound(&tools, &wav);
    for (format, codec) in [(Format::Mp3, "mp3,audio"), (Format::Flac, "flac,audio"), (Format::Ogg, "vorbis,audio")] {
        done(Action::To(format), &wav, &tools, &fx);
        assert_eq!(streams(&tools, &wav.with_extension(format.ext())), [codec], "{format:?}");
    }
    done(Action::Normalize, &wav, &tools, &fx);
    assert_eq!(streams(&tools, &fx.dir().join("tom-normalized.flac")), ["flac,audio"]);

    let mp3 = fx.dir().join("faixa.mp3");
    sound(&tools, &mp3);
    let title = |path: &Path| {
        output(&[&tools.ffprobe, &"-v", &"error", &"-show_entries", &"format_tags=title", &"-of", &"csv=p=0", &path]).trim().to_string()
    };
    assert_eq!(title(&mp3), "Segredo");
    let original = fs::read(&mp3).unwrap();
    let undo = done(Action::StripMetadata, &mp3, &tools, &fx);
    assert_eq!(title(&mp3), "");
    assert_eq!(streams(&tools, &mp3), ["mp3,audio"]);
    assert!(apply_undo_in(&undo, &fx.trash()).is_empty());
    assert_eq!(fs::read(&mp3).unwrap(), original);
}

#[test]
fn pdfs_become_pictures_and_comics_and_shrink() {
    let tools = Tools::system();
    if !have(&[&tools.magick, &tools.pdftoppm, &tools.pdfimages, &tools.zip, &tools.gs, &tools.pdfinfo]) {
        return;
    }
    let fx = Fixture::new();
    let book = pdf(&fx, "livro.pdf", 3);

    let mut seen = Vec::new();
    let outcome = execute(&Action::To(Format::PngPages), std::slice::from_ref(&book), ConflictPolicy::Ask, &tools, &fx.trash(), &|| false, &mut |p| {
        seen.push((p.bytes_done, p.bytes_total))
    })
    .unwrap();
    assert_eq!(outcome.completed, 1, "{:?}", outcome.failed);
    let folder = fx.dir().join("livro (pages)");
    assert_eq!(outcome.undo, vec![UndoAction::TrashCreated(folder.clone())]);
    let mut pages: Vec<String> = fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    pages.sort();
    assert_eq!(pages, ["page-1.png", "page-2.png", "page-3.png"]);
    // Page by page: something between the start and the end.
    assert!(seen.iter().any(|(done, total)| *done > 0 && done < total), "{seen:?}");

    done(Action::To(Format::Cbz), &book, &tools, &fx);
    let cbz = fs::read(fx.dir().join("livro.cbz")).unwrap();
    assert!(cbz.starts_with(b"PK"));
    let entries = cbz.windows(4).filter(|window| window == b"PK\x01\x02").count();
    assert_eq!(entries, 3, "one picture per page");
    // Stored in page order.
    let at = |name: &str| cbz.windows(name.len()).position(|window| window == name.as_bytes()).unwrap();
    assert!(at("page-000.png") < at("page-001.png") && at("page-001.png") < at("page-002.png"));

    done(Action::PdfCompress, &book, &tools, &fx);
    assert_eq!(pdf_pages(&fx.dir().join("livro-compressed.pdf")), 3);

    // Only text: no picture to put in a comic.
    let text = fx.dir().join("texto.pdf");
    let mut target = std::ffi::OsString::from("-sOutputFile=");
    target.push(&text);
    let draw = "/Helvetica findfont 20 scalefont setfont 72 720 moveto (Ola) show showpage";
    output(&[&tools.gs, &"-q", &"-dSAFER", &"-dBATCH", &"-dNOPAUSE", &"-sDEVICE=pdfwrite", &target, &"-c", &draw]);
    let outcome = run(Action::To(Format::Cbz), std::slice::from_ref(&text), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.failed, vec![(text, "The PDF has no images for the CBZ".to_string())]);
    assert!(fx.listing().iter().all(|name| !name.starts_with(".quack-acao") && name != "texto.cbz"), "{:?}", fx.listing());
}

#[test]
fn pdfs_join_and_give_up_pages() {
    let tools = Tools::system();
    if !have(&[&tools.magick, &tools.pdfunite, &tools.pdfseparate, &tools.pdfinfo]) {
        return;
    }
    let fx = Fixture::new();
    let first = pdf(&fx, "a.pdf", 2);
    let second = pdf(&fx, "b.pdf", 3);
    let outcome = run(Action::PdfMerge, &[first.clone(), second], ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    let joined = fx.dir().join("Merged PDFs.pdf");
    assert_eq!(outcome.undo, vec![UndoAction::TrashCreated(joined.clone())]);
    assert_eq!(pdf_pages(&joined), 5);

    done(Action::PdfExtract("1-2, 5".into()), &joined, &tools, &fx);
    assert_eq!(pdf_pages(&fx.dir().join("Merged PDFs (p. 1-2, 5).pdf")), 3);
    done(Action::PdfExtract("2".into()), &first, &tools, &fx);
    assert_eq!(pdf_pages(&fx.dir().join("a (p. 2).pdf")), 1);

    let outcome = run(Action::PdfExtract("2-7".into()), std::slice::from_ref(&first), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.failed, vec![(first.clone(), "The PDF has only 2 pages".to_string())]);
    match run(Action::PdfExtract("um".into()), std::slice::from_ref(&first), ConflictPolicy::Ask, &tools, &fx.trash()) {
        Err(OpFailure::Failed(message)) => assert_eq!(message, "Invalid pages"),
        other => panic!("esperava a recusa: {other:?}"),
    }
    assert!(fx.listing().iter().all(|name| !name.starts_with(".quack-acao")), "{:?}", fx.listing());
}

/// The processes whose working folder is under `root`.
fn working_in(root: &Path) -> Vec<String> {
    fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit()))
        .filter(|entry| fs::read_link(entry.path().join("cwd")).is_ok_and(|cwd| cwd.starts_with(root)))
        .map(|entry| fs::read_to_string(entry.path().join("cmdline")).unwrap_or_default().replace('\0', " "))
        .collect()
}

#[test]
fn cancelling_a_compression_kills_ffmpeg_and_leaves_nothing_half_made() {
    let tools = Tools::system();
    if !have(&[&tools.ffmpeg, &tools.ffprobe]) {
        return;
    }
    let fx = Fixture::new();
    let long = fx.dir().join("longo.mp4");
    video(&tools, &long, "1280x720", 60.0);
    let stop = AtomicBool::new(false);
    let mut seen = Vec::new();
    let outcome = execute(
        &Action::VideoCompress,
        std::slice::from_ref(&long),
        ConflictPolicy::Ask,
        &tools,
        &fx.trash(),
        &|| stop.load(Ordering::Relaxed),
        &mut |p| {
            seen.push((p.bytes_done, p.bytes_total));
            // Real progress from ffmpeg: somewhere past the start, short of the end.
            if p.bytes_done > 0 && p.bytes_done < p.bytes_total {
                stop.store(true, Ordering::Relaxed);
            }
        },
    )
    .unwrap();
    assert!(outcome.cancelled, "{seen:?}");
    assert_eq!(outcome.completed, 0);
    assert!(outcome.undo.is_empty());
    assert_eq!(fx.listing(), ["longo.mp4"], "nada pela metade");
    assert!(working_in(fx.root.path()).is_empty(), "{:?}", working_in(fx.root.path()));
}
