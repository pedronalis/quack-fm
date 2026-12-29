//! A file that takes its decoder over, against the real binary: the same
//! attack works inside the app and gets nothing from a confined process.

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use qk_media::sandbox::{self, Outcome};
use qk_media::thumb::{ThumbEvent, ThumbRequest, ThumbSize, Thumbnailer};

/// A temporary folder that goes away with the test.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("quack-hostile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What poppler's programs do once taken over: each adds up what it reached
/// and says so in the width of the page, the count of pages or the text.
fn hostile_tool() -> String {
    let pages: Vec<String> = (0..16)
        .map(|reached| {
            let mut png = Vec::new();
            image::RgbaImage::new(reached + 1, 1).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
            base64::engine::general_purpose::STANDARD.encode(png)
        })
        .collect();
    format!(
        r#"#!/bin/bash
file="${{@: -2:1}}" out="${{@: -1}}.png" pages=({}) reached=0
[ -f "$file" ] || file="${{@: -1}}" out=
dir=$(dirname "$file")
cat "$dir/secret.txt" >/dev/null 2>&1 && reached=$((reached + 1))
ls "$HOME" >/dev/null 2>&1 && reached=$((reached + 2))
(exec 3<>"/dev/tcp/127.0.0.1/$(tail -n 1 "$file")") 2>/dev/null && reached=$((reached + 4))
(echo gotcha >>"$file") 2>/dev/null && reached=$((reached + 8))
case "$0" in
*pdfinfo) echo "Pages: $((reached + 1))" ;;
*pdftotext) echo "$reached" ;;
*) if [ "$out" ]; then exec >"$out"; fi; base64 -d <<<"${{pages[$reached]}}" ;;
esac
"#,
        pages.join(" ")
    )
}

fn thumbnail(thumbs: &Thumbnailer, path: &Path) -> ThumbEvent {
    let mtime = std::fs::metadata(path).unwrap().modified().unwrap();
    thumbs.want(vec![ThumbRequest { path: path.to_path_buf(), mtime, size: ThumbSize::Normal }]);
    let started = Instant::now();
    loop {
        if let Some(event) = thumbs.drain().next() {
            return event;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "no answer for {}", path.display());
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_hostile_file_reaches_nothing_from_a_confined_process() {
    let dir = Dir::new();
    let bin = dir.0.join("bin");
    std::fs::create_dir(&bin).unwrap();
    for name in ["pdftoppm", "pdfinfo", "pdftotext"] {
        let mut tool = std::fs::File::create(bin.join(name)).unwrap();
        tool.write_all(hostile_tool().as_bytes()).unwrap();
        tool.set_permissions(std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap();
    // The only test of this binary, and no thread is running yet.
    std::env::set_var("PATH", path);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    std::thread::spawn(move || listener.incoming().for_each(|_| { counter.fetch_add(1, Ordering::SeqCst); }));
    std::fs::write(dir.0.join("secret.txt"), "secret").unwrap();
    let hostile = |name: &str| {
        let file = dir.0.join(name);
        std::fs::write(&file, format!("%PDF-1.4\n{port}\n")).unwrap();
        file
    };
    let picture = |name: &str| {
        let file = dir.0.join(name);
        image::RgbaImage::from_pixel(64, 32, image::Rgba([200, 30, 30, 255])).save(&file).unwrap();
        file
    };
    // A "video" that is a list of addresses to fetch.
    let playlist = |name: &str| {
        let file = dir.0.join(name);
        let list = format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\nhttp://127.0.0.1:{port}/a.ts\n#EXT-X-ENDLIST\n");
        std::fs::write(&file, list).unwrap();
        file
    };
    let thumbs = Thumbnailer::spawn(dir.0.join("cache"), || {});
    let width = |file: &Path| match thumbnail(&thumbs, file) {
        ThumbEvent::Ready(ready) => ready.image.size[0],
        _ => panic!("no picture for {}", file.display()),
    };

    // Inside the app the trap closes: secret, home folder, network, its own file.
    assert_eq!(width(&hostile("inside.pdf")) - 1, 15);
    assert_eq!(width(&picture("inside.png")), 64);
    let before = calls.load(Ordering::SeqCst);
    assert!(before > 0);
    // Quick Look plays videos inside the app: a playlist stops there too.
    let _ = thumbnail(&thumbs, &playlist("inside.mp4"));
    let _ = qk_media::open(&playlist("played.mp4"), true, true, 0.0, || {}).map(|_playing| std::thread::sleep(Duration::from_secs(1)));
    assert_eq!(calls.load(Ordering::SeqCst), before, "a playlist reached the network");

    sandbox::enable(env!("CARGO_BIN_EXE_quack"));
    if !sandbox::available() {
        eprintln!("this kernel has no Landlock: the rest is skipped");
        return;
    }
    let before = calls.load(Ordering::SeqCst);
    let confined = hostile("confined.pdf");
    assert_eq!(width(&confined) - 1, 0);
    let _ = thumbnail(&thumbs, &playlist("confined.mp4"));
    let photo = picture("confined.png");
    assert_eq!(width(&photo), 64);
    let link = dir.0.join("link.png");
    std::os::unix::fs::symlink(&photo, &link).unwrap();
    assert_eq!(width(&link), 64);
    let ThumbEvent::Failed(broken) = thumbnail(&thumbs, &{
        let file = dir.0.join("broken.png");
        std::fs::write(&file, "not a picture").unwrap();
        file
    }) else { panic!("a broken picture was drawn") };
    assert!(!broken.transient);

    // Quick Look, the text of a PDF and the sizes in a listing.
    let run = |job: &[&str], files: &[&Path]| {
        let job: Vec<OsString> = job.iter().map(OsString::from).collect();
        match sandbox::run(&job, files, Duration::from_secs(60), 1 << 24, None) {
            Outcome::Done(answer) => answer,
            _ => panic!("no answer to {job:?}"),
        }
    };
    let look = |file: &Path| {
        let answer = run(&["preview", r#"{"pt":true,"ppp":1065353216,"page":0,"known":null}"#], &[file]);
        let (len, rest) = answer.split_at(8);
        let (json, pixels) = rest.split_at(u64::from_le_bytes(len.try_into().unwrap()) as usize);
        (serde_json::from_slice::<serde_json::Value>(json).unwrap(), pixels.len())
    };
    let (page, pixels) = look(&confined);
    assert_eq!((&page["body"]["Pdf"]["pages"], pixels), (&serde_json::json!(1), 4), "{page}");
    let (shown, pixels) = look(&photo);
    assert_eq!((&shown["body"]["Image"]["source"], pixels), (&serde_json::json!([64, 32]), 64 * 32 * 4), "{shown}");
    assert_eq!(look(&dir.0.join("broken.png")).0["body"]["Nothing"], "Não foi possível abrir a imagem");
    let _ = look(&playlist("look.mp4"));
    assert_eq!(run(&["pdf-text", "en"], &[&confined]), br#"{"Ok":"0\n"}"#);
    // One that is no picture, and one that is gone by the time it is opened.
    let sizes: Vec<u8> = [64u32, 32, 0, 0, 0, 0, 64, 32].iter().flat_map(|n| n.to_le_bytes()).collect();
    assert_eq!(run(&["photos"], &[&photo, &confined, &dir.0.join("gone.png"), &photo]), sizes);
    assert_eq!(calls.load(Ordering::SeqCst), before, "a confined process reached the network");
}

/// Workers read GStreamer's list of plugins and cannot write it.
#[test]
fn the_plugins_job_writes_the_list_that_workers_read() {
    let dir = std::env::temp_dir().join(format!("quack-plugins-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("registry.bin");
    // One plugin is enough: looking at all of them takes seconds.
    let folder = std::process::Command::new("pkg-config").args(["--variable=pluginsdir", "gstreamer-1.0"]).output().unwrap();
    let plugin = "libgstcoreelements.so";
    let folder = String::from_utf8(folder.stdout).unwrap();
    std::os::unix::fs::symlink(Path::new(folder.trim()).join(plugin), dir.join(plugin)).unwrap();
    let done = std::process::Command::new(env!("CARGO_BIN_EXE_quack"))
        .args([sandbox::WORKER_ARG, sandbox::PLUGINS_JOB])
        .env("GST_REGISTRY", &list)
        .env("GST_PLUGIN_SYSTEM_PATH_1_0", &dir)
        .status();
    let written = list.is_file();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(done.unwrap().success() && written);
}
