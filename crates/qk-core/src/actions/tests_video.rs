//! "Upscale 2×" on a video against fake programs: the blocks it cuts the
//! video into, where they wait, how a new run resumes, and what a cancel or
//! a failure keeps.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::tests::Fixture;
use super::tests_tools::{cancelled_run, fake, kept, make, nothing, progress_of, real};
use super::*;
use crate::ops::{ConflictPolicy, UndoAction};

/// The fake ffprobe's video: 24 frames a second, `frames` of them.
fn probe_body(frames: u64, sound: &str) -> String {
    format!(
        r#"case " $* " in
  *" a "*) echo {sound} ;;
  *) printf 'r_frame_rate=24/1\navg_frame_rate=24/1\nnb_frames={frames}\nheight=180\ncolor_space=unknown\nduration={}\n' ;;
esac"#,
        frames as f64 / 24.0
    )
}

/// The fake ffmpeg, in its three parts: drawing a block's frames (from the
/// tick its grid starts at, at most `-frames:v`, none past `frames`),
/// encoding the upscaled ones (the block says how many) and joining the
/// blocks (the result is the list, then the sound).
fn ffmpeg_body(fx: &Fixture, frames: u64) -> String {
    let log = fx.root.path().join("ffmpeg.args");
    format!(
        r#"{{ printf '%s\n' "$@"; echo ---; }} >> '{log}'
for last; do :; done
case " $* " in
  *" concat "*)
    prev=; for a; do [ "$prev" = -i ] && {{ list=$a; break; }}; prev=$a; done
    {{ cat "$list"; echo som; }} > "$last" ;;
  *" quadros/%06d.png "*)
    start=0; most=0; prev=
    for a; do
      [ "$prev" = -vf ] && start=$(printf '%s' "$a" | sed -n 's/.*start_time=\([0-9.]*\).*/\1/p' | awk '{{ printf "%.0f", $1 * 24 }}')
      [ "$prev" = -frames:v ] && most=$a
      prev=$a
    done
    n=$(({frames} - start)); [ $n -gt $most ] && n=$most; [ $n -lt 0 ] && n=0
    i=1; while [ $i -le $n ]; do : > "quadros/$(printf %06d $i).png"; i=$((i + 1)); done ;;
  *" ampliados/%06d.png "*)
    echo "bloco de $(ls ampliados | wc -l) quadros" > "$last" ;;
esac"#,
        log = log.display()
    )
}

/// The fake upscayl: each frame of `-i` into `-o`, saying "x -> y done"
/// the way `-v` does. Its `n`-th run (from 1) does `nth` first.
fn upscayl_body(fx: &Fixture, nth: u32, then: &str) -> String {
    let count = fx.root.path().join("upscayl.count");
    let log = fx.root.path().join("upscayl.args");
    format!(
        r#"{{ printf '%s\n' "$@"; echo ---; }} >> '{log}'
n=$(($(cat '{count}' 2>/dev/null || echo 0) + 1)); echo $n > '{count}'
while [ $# -gt 0 ]; do case $1 in -i) in=$2 ;; -o) out=$2 ;; esac; shift; done
if [ $n -eq {nth} ]; then {then}; fi
for f in $(ls "$in"); do : > "$out/$f"; echo "$in/$f -> $out/$f done" >&2; done"#,
        log = log.display(),
        count = count.display()
    )
}

/// Tools with a fake ffmpeg, ffprobe and upscayl, the light model, and the
/// blocks kept in the fixture.
fn video_tools(fx: &Fixture, frames: u64, sound: &str, upscayl: &str) -> Tools {
    let mut tools = nothing(fx);
    tools.ffprobe = fake(fx, "ffprobe", &probe_body(frames, sound));
    tools.ffmpeg = fake(fx, "ffmpeg", &ffmpeg_body(fx, frames));
    tools.upscayl = fake(fx, "upscayl-bin", upscayl);
    fs::create_dir_all(&tools.upscayl_models).unwrap();
    for ext in ["param", "bin"] {
        fs::write(tools.upscayl_models.join(format!("upscayl-lite-4x.{ext}")), b"modelo").unwrap();
    }
    tools.blocks = fx.root.path().join("ampliar");
    tools
}

/// Each run of a fake, as its arguments.
fn calls(fx: &Fixture, name: &str) -> Vec<Vec<String>> {
    let text = fs::read_to_string(fx.root.path().join(format!("{name}.args"))).unwrap_or_default();
    text.split("---\n").filter(|call| !call.is_empty()).map(|call| call.lines().map(str::to_string).collect()).collect()
}

/// The value after `flag` in a call.
fn after<'a>(call: &'a [String], flag: &str) -> Option<&'a str> {
    call.iter().position(|arg| arg == flag).and_then(|at| call.get(at + 1)).map(String::as_str)
}

/// The fake ffmpeg's runs that drew a block's frames.
fn draws(fx: &Fixture) -> Vec<Vec<String>> {
    calls(fx, "ffmpeg").into_iter().filter(|call| call.last().is_some_and(|out| out == "quadros/%06d.png")).collect()
}

/// Where each block's grid started, in seconds.
fn drawn(fx: &Fixture) -> Vec<String> {
    draws(fx)
        .iter()
        .map(|call| {
            let filter = after(call, "-vf").unwrap_or_default();
            filter.split([',', ':']).find_map(|part| part.strip_prefix("start_time=")).unwrap_or_default().to_string()
        })
        .collect()
}

/// What is in the blocks' folder of the video `input`.
fn blocks_of(tools: &Tools, input: &Path) -> Option<Vec<String>> {
    let dir = tools.blocks.join(blocks_key(input, &fs::metadata(input).unwrap()));
    let mut names: Vec<String> = fs::read_dir(dir).ok()?.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    Some(names)
}

fn video(fx: &Fixture) -> PathBuf {
    let input = fx.dir().join("v.mp4");
    fs::write(&input, b"video").unwrap();
    input
}

#[test]
fn a_video_upscales_in_blocks_of_240_frames_and_gets_its_sound_back() {
    let fx = Fixture::new();
    let tools = video_tools(&fx, 600, "aac", &upscayl_body(&fx, 0, ":"));
    let input = video(&fx);
    let (outcome, seen) = progress_of(Action::Upscale(2), std::slice::from_ref(&input), &tools, &fx);
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    let out = fx.dir().join("v-2x.mp4");
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        "file 'bloco-00000.mp4'\nfile 'bloco-00001.mp4'\nfile 'bloco-00002.mp4'\nsom\n"
    );
    assert_eq!(outcome.undo, vec![UndoAction::TrashCreated(out)]);
    assert_eq!(fx.listing(), ["v-2x.mp4", "v.mp4"]);

    // 240 + 240 + 120 frames; the fourth block draws none: the end. Each
    // anchors the grid at its own first tick, decoding from 2 s before.
    assert_eq!(drawn(&fx), ["0.000000", "10.000000", "20.000000", "30.000000"]);
    let draws = draws(&fx);
    assert_eq!(after(&draws[0], "-ss"), None);
    assert_eq!(after(&draws[1], "-ss"), Some("8.000000"));
    let first = &draws[0];
    assert!(first.contains(&"-copyts".to_string()) && first.contains(&"-start_at_zero".to_string()), "{first:?}");
    assert_eq!(after(first, "-frames:v"), Some("240"));
    assert_eq!(after(first, "-fps_mode"), Some("passthrough"));
    assert!(after(first, "-vf").is_some_and(|filter| filter.starts_with("fps=fps=24/1:start_time=0.000000,")), "{first:?}");
    assert_eq!(after(first, "-i"), Some("entrada.mp4"));
    let upscayl = calls(&fx, "upscayl");
    assert_eq!(upscayl.len(), 3);
    for flag_value in [("-s", "2"), ("-n", "upscayl-lite-4x"), ("-t", "192"), ("-f", "png"), ("-i", "quadros"), ("-o", "ampliados")] {
        assert_eq!(after(&upscayl[0], flag_value.0), Some(flag_value.1), "{:?}", upscayl[0]);
    }
    assert!(upscayl[0].contains(&"-v".to_string()));
    let encoded: Vec<_> = calls(&fx, "ffmpeg").into_iter().filter(|call| after(call, "-framerate").is_some()).collect();
    assert_eq!(encoded.len(), 3);
    assert_eq!(after(&encoded[0], "-framerate"), Some("24/1"));
    assert_eq!(after(&encoded[0], "-c:v"), Some("libx264"));
    let join = calls(&fx, "ffmpeg").pop().unwrap();
    assert_eq!(after(&join, "-c:a"), Some("copy"));
    assert_eq!(after(&join, "-c:v"), Some("copy"));

    // Frames as the meter: each block's frames move the bar, the end fills it.
    assert!(seen.contains(&(240, 600)) && seen.contains(&(480, 600)) && seen.contains(&(599, 600)), "{seen:?}");
    assert!(seen.windows(2).all(|pair| pair[0].0 <= pair[1].0 || pair[0].1 != pair[1].1), "{seen:?}");
    assert_eq!(seen.last(), Some(&(600, 600)));
    // Done: the blocks' folder is gone.
    assert_eq!(fs::read_dir(&tools.blocks).unwrap().count(), 0);
}

#[test]
fn a_failed_block_keeps_the_blocks_done_and_a_new_run_resumes_there() {
    let fx = Fixture::new();
    // The second block fails halfway.
    let failing = upscayl_body(&fx, 2, "echo 'quadros/000001.png -> ampliados/000001.png done' >&2; echo 'vkQueueSubmit failed' >&2; exit 3");
    let tools = video_tools(&fx, 600, "aac", &failing);
    let input = video(&fx);
    let (outcome, _) = progress_of(Action::Upscale(2), std::slice::from_ref(&input), &tools, &fx);
    assert_eq!(outcome.completed, 0);
    assert_eq!(outcome.failed.len(), 1);
    assert!(outcome.failed[0].1.contains("vkQueueSubmit failed"), "{:?}", outcome.failed);
    assert_eq!(fx.listing(), ["v.mp4"]);
    // The first block waits; no frames, no partial block, no list.
    assert_eq!(blocks_of(&tools, &input).unwrap(), [".trava", "bloco-00000.mp4", "entrada.mp4"]);

    // Again: from the second block on, never the first.
    fs::remove_file(fx.root.path().join("ffmpeg.args")).unwrap();
    let (outcome, seen) = progress_of(Action::Upscale(2), std::slice::from_ref(&input), &tools, &fx);
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    assert_eq!(drawn(&fx), ["10.000000", "20.000000", "30.000000"]);
    // 1 + the failed one + 2 now.
    assert_eq!(calls(&fx, "upscayl").len(), 4);
    assert_eq!(
        fs::read_to_string(fx.dir().join("v-2x.mp4")).unwrap(),
        "file 'bloco-00000.mp4'\nfile 'bloco-00001.mp4'\nfile 'bloco-00002.mp4'\nsom\n"
    );
    // The bar starts where the blocks done leave it.
    assert_eq!(seen.get(1), Some(&(240, 600)), "{seen:?}");
    assert_eq!(blocks_of(&tools, &input), None);
}

#[test]
fn cancelling_a_video_upscale_kills_upscayl_and_keeps_the_blocks_done() {
    let fx = Fixture::new();
    let pid = fx.root.path().join("upscayl.pid");
    let hangs = format!("echo $$ > '{}'; echo 'quadros/000001.png -> ampliados/000001.png done' >&2; exec sleep 30", pid.display());
    let tools = video_tools(&fx, 600, "aac", &upscayl_body(&fx, 2, &hangs));
    let input = video(&fx);
    // `cancelled_run` cancels at the first progress past 0: the first block
    // is 240 frames in, so let it pass first.
    let (outcome, took) = {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let start = std::time::Instant::now();
        let outcome = execute(&Action::Upscale(2), std::slice::from_ref(&input), ConflictPolicy::Ask, &tools, &fx.trash(), &|| {
            cancel.load(std::sync::atomic::Ordering::Relaxed) || start.elapsed() > Duration::from_secs(10)
        }, &mut |p| {
            if p.bytes_done > 240 {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        })
        .unwrap();
        (outcome, start.elapsed())
    };
    assert!(outcome.cancelled && outcome.completed == 0, "{outcome:?}");
    assert!(took < Duration::from_secs(8), "{took:?}");
    let pid = fs::read_to_string(&pid).unwrap();
    assert!(!Path::new(&format!("/proc/{}", pid.trim())).exists(), "o upscayl continua vivo");
    assert_eq!(fx.listing(), ["v.mp4"]);
    assert_eq!(blocks_of(&tools, &input).unwrap(), [".trava", "bloco-00000.mp4", "entrada.mp4"]);

    // A cancel before the first frame keeps nothing new and loses nothing.
    let (outcome, _) = cancelled_run(Action::Upscale(2), &input, &tools, &fx);
    assert!(outcome.cancelled, "{outcome:?}");
    assert!(blocks_of(&tools, &input).unwrap().contains(&"bloco-00000.mp4".to_string()));
}

#[test]
fn sound_an_mp4_plays_badly_becomes_aac_and_a_video_with_none_has_none_to_copy() {
    let fx = Fixture::new();
    let tools = video_tools(&fx, 10, "pcm_s16le", &upscayl_body(&fx, 0, ":"));
    let input = video(&fx);
    let (outcome, _) = progress_of(Action::Upscale(2), std::slice::from_ref(&input), &tools, &fx);
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    let join = calls(&fx, "ffmpeg").pop().unwrap();
    assert_eq!(after(&join, "-c:a"), Some("aac"));
    assert!(join.windows(2).any(|pair| pair == ["-map", "1:a?"]), "{join:?}");
    // 10 frames: one short block, then the end.
    assert_eq!(drawn(&fx).len(), 2);

    let fx = Fixture::new();
    let tools = video_tools(&fx, 10, "", &upscayl_body(&fx, 0, ":"));
    let input = video(&fx);
    let (outcome, _) = progress_of(Action::Upscale(2), std::slice::from_ref(&input), &tools, &fx);
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    assert_eq!(after(&calls(&fx, "ffmpeg").pop().unwrap(), "-c:a"), Some("copy"));
}

#[test]
fn a_video_upscale_without_its_model_frames_or_program_says_so() {
    let fx = Fixture::new();
    let mut tools = video_tools(&fx, 600, "aac", &upscayl_body(&fx, 0, ":"));
    let input = video(&fx);
    fs::remove_file(tools.upscayl_models.join("upscayl-lite-4x.bin")).unwrap();
    // Remacri is there, but a video takes the light model.
    fs::write(tools.upscayl_models.join("remacri-4x.param"), b"m").unwrap();
    fs::write(tools.upscayl_models.join("remacri-4x.bin"), b"m").unwrap();
    let refused = |tools: &Tools| match super::tests::run(Action::Upscale(2), std::slice::from_ref(&input), ConflictPolicy::Ask, tools, &fx.trash()) {
        Err(crate::ops::OpFailure::Failed(why)) => why,
        other => panic!("esperava a recusa: {other:?}"),
    };
    assert_eq!(refused(&tools), "The upscayl-lite-4x model is missing");
    fs::write(tools.upscayl_models.join("upscayl-lite-4x.bin"), b"m").unwrap();
    let ffmpeg = tools.ffmpeg.clone();
    tools.ffmpeg = fx.root.path().join("nenhum/ffmpeg");
    assert_eq!(refused(&tools), "ffmpeg is not installed");
    tools.ffmpeg = ffmpeg;

    // A video with no frames: nothing drawn, nothing made.
    let tools = video_tools(&fx, 0, "aac", &upscayl_body(&fx, 0, ":"));
    let outcome = super::tests::run(Action::Upscale(2), std::slice::from_ref(&input), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.failed.iter().map(|(_, why)| why.as_str()).collect::<Vec<_>>(), ["The video has no frames"]);
    assert_eq!(fx.listing(), ["v.mp4"]);
}

#[test]
fn blocks_nobody_came_back_to_in_two_weeks_are_deleted() {
    let fx = Fixture::new();
    let tools = video_tools(&fx, 10, "aac", &upscayl_body(&fx, 0, ":"));
    let (old, new) = (tools.blocks.join("velho"), tools.blocks.join("novo"));
    for dir in [&old, &new] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("bloco-00000.mp4"), b"bloco").unwrap();
    }
    let weeks_ago = SystemTime::now() - Duration::from_secs(15 * 24 * 3600);
    fs::File::open(&old).unwrap().set_modified(weeks_ago).unwrap();
    let input = video(&fx);
    let outcome = super::tests::run(Action::Upscale(2), std::slice::from_ref(&input), ConflictPolicy::Ask, &tools, &fx.trash()).unwrap();
    assert_eq!(outcome.completed, 1);
    assert!(!old.exists() && new.join("bloco-00000.mp4").is_file());
}

#[test]
fn the_blocks_key_follows_the_video_and_changes_with_it() {
    let fx = Fixture::new();
    let input = video(&fx);
    let key = |path: &Path| blocks_key(path, &fs::metadata(path).unwrap());
    let first = key(&input);
    assert_eq!(first.len(), 32);
    assert_eq!(key(&input), first);
    let other = fx.dir().join("w.mp4");
    fs::copy(&input, &other).unwrap();
    fs::File::open(&other).unwrap().set_modified(fs::metadata(&input).unwrap().modified().unwrap()).unwrap();
    assert_ne!(key(&other), first, "outro caminho");
    fs::write(&input, b"video editado").unwrap();
    assert_ne!(key(&input), first, "outro tamanho");
    assert!(upscayl_done("quadros/000001.png -> ampliados/000001.png done"));
    assert!(!upscayl_done("12,50%"));
    assert_eq!(block_name(12), "bloco-00012.mp4");
}

#[test]
fn ffprobe_answers_give_the_rate_frames_and_colors() {
    let hd = "r_frame_rate=30000/1001\navg_frame_rate=30000/1001\nnb_frames=900\nheight=1080\ncolor_space=bt709\ncolor_primaries=bt709\ncolor_transfer=bt709\nduration=30.030000\n";
    let info = video_info(hd).unwrap();
    assert_eq!(info.rate, "30000/1001");
    assert!((info.fps - 29.97).abs() < 0.01);
    assert_eq!(info.frames, 900);
    assert_eq!(info.colors.matrix, "bt709");
    // A phone's: frames uncounted, the rate as an average, colors not said.
    let phone = "r_frame_rate=90000/1\navg_frame_rate=1797000/59923\nnb_frames=N/A\nheight=1920\ncolor_space=unknown\nduration=10.000000\n";
    let info = video_info(phone).unwrap();
    assert_eq!(info.rate, "1797000/59923");
    assert_eq!(info.frames, 300);
    assert_eq!((info.colors.matrix, info.colors.space.as_str(), info.colors.transfer.as_str()), ("bt709", "bt709", "bt709"));
    // An old camera's: BT.601 below 720 lines.
    let sd = "avg_frame_rate=0/0\nr_frame_rate=25/1\nheight=480\nduration=4\n";
    let info = video_info(sd).unwrap();
    assert_eq!((info.rate.as_str(), info.frames), ("25/1", 100));
    assert_eq!((info.colors.matrix, info.colors.space.as_str()), ("bt601", "smpte170m"));
    // Wide colors without HDR keep their own matrix and tags.
    let wide = "avg_frame_rate=60/1\nheight=2160\ncolor_space=bt2020nc\ncolor_primaries=bt2020\ncolor_transfer=bt2020-10\n";
    let colors = video_info(wide).unwrap().colors;
    assert_eq!((colors.matrix, colors.space.as_str(), colors.primaries.as_str(), colors.transfer.as_str()), ("bt2020", "bt2020nc", "bt2020", "bt2020-10"));
    assert!(!colors.tonemap);
    // HDR (PQ, HLG) becomes SDR: upscayl's pictures have 8 bits.
    for transfer in ["smpte2084", "arib-std-b67"] {
        let hdr = format!("avg_frame_rate=60/1\nheight=2160\ncolor_space=bt2020nc\ncolor_primaries=bt2020\ncolor_transfer={transfer}\n");
        let colors = video_info(&hdr).unwrap().colors;
        assert!(colors.tonemap, "{transfer}");
        assert_eq!((colors.matrix, colors.space.as_str(), colors.primaries.as_str(), colors.transfer.as_str()), ("bt709", "bt709", "bt709", "bt709"));
        let info = VideoInfo { colors, ..VideoInfo::default() };
        let [draw, _, encode] = upscale_block(Path::new("entrada.mp4"), &info, 0, &Tools::system());
        let filter = |step: &Step| step.argv.windows(2).find(|pair| pair[0] == "-vf").map(|pair| pair[1].to_string_lossy().into_owned());
        assert!(filter(&draw).is_some_and(|f| f.contains("tonemap=tonemap=hable")), "{:?}", draw.argv);
        assert!(encode.argv.windows(2).any(|pair| pair[0] == "-color_trc" && pair[1] == "bt709"));
    }
    // Sound: codecs by name; a complaint makes nothing sure.
    assert_eq!(sound_codecs("aac\npcm_s16le\n"), Some(vec!["aac", "pcm_s16le"]));
    assert_eq!(sound_codecs(""), Some(vec![]));
    assert_eq!(sound_codecs("[mov,mp4 @ 0x1] stream 1, offset 0x30: partial file\naac"), None);
    assert_eq!(video_info("height=1080\nduration=3\n"), None);
    assert_eq!(video_info("avg_frame_rate=0/0\nr_frame_rate=0/0\n"), None);
}

/// What ffprobe says of `path`'s first video and its sound, counting frames.
fn real_streams(tools: &Tools, path: &Path) -> String {
    let step = Step {
        argv: super::os(&[
            &tools.ffprobe,
            &"-v",
            &"error",
            &"-count_frames",
            &"-show_entries",
            &"stream=codec_type,codec_name,width,height,nb_read_frames:format=duration",
            &"-of",
            &"compact",
            &path,
        ]),
        meter: Meter::Whole,
    };
    let mut said = String::new();
    run_step(&step, Path::new("/"), &|| false, &mut |line| {
        said.push_str(line);
        said.push('\n');
    })
    .unwrap();
    said
}

/// A video whose frame `n` is a flat gray of level `n mod 20` (luma
/// 20 + 10 × level), with sound: a frame twice or missing shows in the levels.
fn counter_video(tools: &Tools, path: &Path, seconds: u32) {
    let source = format!("color=c=black:s=64x36:r=30:d={seconds},geq=lum=20+10*mod(N\\,20):cb=128:cr=128");
    let sound = format!("sine=frequency=440:duration={seconds}");
    make(&[
        &tools.ffmpeg, &"-hide_banner", &"-loglevel", &"error", &"-f", &"lavfi", &"-i", &source, &"-f", &"lavfi", &"-i", &sound,
        &"-c:v", &"libx264", &"-pix_fmt", &"yuv420p", &"-c:a", &"aac", &"-shortest", &path,
    ]);
}

/// The gray level of each frame of a [`counter_video`] (after upscaling).
fn levels(tools: &Tools, path: &Path) -> Vec<i64> {
    let graph = format!("movie={},signalstats", path.display());
    let step = Step {
        argv: super::os(&[&tools.ffprobe, &"-v", &"error", &"-f", &"lavfi", &"-i", &graph, &"-show_entries", &"frame_tags=lavfi.signalstats.YAVG", &"-of", &"csv=p=0"]),
        meter: Meter::Whole,
    };
    let mut levels = Vec::new();
    run_step(&step, Path::new("/"), &|| false, &mut |line| {
        if let Ok(luma) = line.trim().trim_end_matches(',').parse::<f64>() {
            levels.push(((luma - 20.0) / 10.0).round() as i64);
        }
    })
    .unwrap();
    levels
}

/// The levels go up one by one (20 wraps to 0), after the copies of the
/// first frame that fill in until a late video starts: how many of those.
fn padding_then_steady(levels: &[i64]) -> usize {
    let padding = levels.iter().take_while(|level| **level == levels[0]).count() - 1;
    let bad: Vec<(usize, i64, i64)> = levels[padding..]
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| (pair[1] - pair[0]).rem_euclid(20) != 1)
        .map(|(at, pair)| (padding + at + 1, pair[0], pair[1]))
        .collect();
    assert!(bad.is_empty(), "repeated or missing frame (position, before, after): {bad:?}");
    padding
}

/// The real ffmpeg draws, encodes and joins (on the CPU); a stand-in for
/// upscayl doubles the frames with ffmpeg too, so no GPU is touched. Two
/// videos of 10 s, 300 frames: an MP4, and an MKV whose picture starts
/// 0,1 s after its sound. Across the blocks' seams no frame comes twice or
/// goes missing, and the late picture stays in step with the sound.
#[test]
fn a_video_upscales_for_real_across_blocks_with_a_stand_in_for_upscayl() {
    let system = Tools::system();
    if !super::executable(&system.ffmpeg) || !super::executable(&system.ffprobe) {
        eprintln!("no ffmpeg/ffprobe: test skipped");
        return;
    }
    let fx = Fixture::new();
    let mut tools = nothing(&fx);
    tools.ffmpeg = system.ffmpeg.clone();
    tools.ffprobe = system.ffprobe.clone();
    let double = format!(
        r#"while [ $# -gt 0 ]; do case $1 in -i) in=$2 ;; -o) out=$2 ;; esac; shift; done
'{ffmpeg}' -hide_banner -nostdin -loglevel error -i "$in/%06d.png" -vf scale=iw*2:ih*2 "$out/%06d.png" || exit 1
for f in $(ls "$in"); do echo "$in/$f -> $out/$f done" >&2; done"#,
        ffmpeg = system.ffmpeg.display()
    );
    tools.upscayl = fake(&fx, "upscayl-bin", &double);
    fs::create_dir_all(&tools.upscayl_models).unwrap();
    for ext in ["param", "bin"] {
        fs::write(tools.upscayl_models.join(format!("upscayl-lite-4x.{ext}")), b"modelo").unwrap();
    }
    tools.blocks = fx.root.path().join("ampliar");
    let mp4 = fx.dir().join("contador.mp4");
    counter_video(&tools, &mp4, 10);
    let mkv = fx.dir().join("atrasado.mkv");
    make(&[
        &tools.ffmpeg, &"-hide_banner", &"-loglevel", &"error", &"-itsoffset", &"0.1", &"-i", &mp4, &"-i", &mp4,
        &"-map", &"0:v", &"-map", &"1:a", &"-c", &"copy", &mkv,
    ]);
    let (outcome, seen) = progress_of(Action::Upscale(2), &[mp4, mkv], &tools, &fx);
    assert_eq!((outcome.completed, &outcome.failed), (2, &Vec::new()));

    let out = fx.dir().join("contador-2x.mp4");
    let said = real_streams(&tools, &out);
    assert!(said.contains("codec_name=h264|codec_type=video|width=128|height=72|nb_read_frames=300"), "{said}");
    assert!(said.contains("codec_name=aac|codec_type=audio"), "{said}");
    assert!(said.contains("duration=10.0"), "{said}");
    let mp4_levels = levels(&tools, &out);
    assert_eq!(mp4_levels.len(), 300);
    assert_eq!(padding_then_steady(&mp4_levels), 0);
    assert!(seen.contains(&(240, 300)) && seen.contains(&(299, 300)), "{seen:?}");

    // The late picture: ~0,1 s of its first frame in front (3 or 4 frames
    // at 30 a second), then all 300, one each.
    let late = levels(&tools, &fx.dir().join("atrasado-2x.mp4"));
    let padding = padding_then_steady(&late);
    assert!((3..=4).contains(&padding), "{padding} quadros na frente");
    assert_eq!(late.len(), 300 + padding);
    assert_eq!(fs::read_dir(&tools.blocks).unwrap().count(), 0);
}

#[test]
fn a_video_that_says_neither_frames_nor_length_is_counted_and_doubtful_sound_becomes_aac() {
    let fx = Fixture::new();
    let mut tools = video_tools(&fx, 300, "aac", &upscayl_body(&fx, 0, ":"));
    tools.ffprobe = fake(
        &fx,
        "ffprobe",
        r#"case " $* " in
  *" -count_packets "*) echo 300 ;;
  *" a "*) echo '[aac @ 0x1] Invalid data found'; exit 1 ;;
  *) printf 'avg_frame_rate=24/1\nheight=180\n' ;;
esac"#,
    );
    let input = video(&fx);
    let (outcome, seen) = progress_of(Action::Upscale(2), std::slice::from_ref(&input), &tools, &fx);
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    assert!(seen.contains(&(240, 300)), "{seen:?}");
    assert_eq!(after(&calls(&fx, "ffmpeg").pop().unwrap(), "-c:a"), Some("aac"));
}

/// Uses the GPU: run by hand, once, then look for a GPU fault
/// (`journalctl -k --since -5min | grep -i xid`). The blocks wait in the
/// real `~/.cache/quack/ampliar`, and are gone at the end.
#[test]
#[ignore = "uses the GPU: run it by hand"]
fn real_video_upscale_doubles_a_video_on_the_gpu() {
    let tools = real(|t| vec![t.ffmpeg.clone(), t.ffprobe.clone(), t.upscayl.clone()]).expect("faltam programas");
    let dir = kept("ampliar-video");
    let input = dir.join("4-original.mp4");
    make(&[
        &tools.ffmpeg, &"-hide_banner", &"-loglevel", &"error", &"-f", &"lavfi", &"-i", &"testsrc2=size=320x180:rate=30:duration=3",
        &"-f", &"lavfi", &"-i", &"sine=frequency=440:duration=3", &"-c:v", &"libx264", &"-pix_fmt", &"yuv420p", &"-c:a", &"aac",
        &"-shortest", &input,
    ]);
    let blocks = tools.blocks.join(blocks_key(&input, &fs::metadata(&input).unwrap()));
    let fx = Fixture::new();
    let mut seen = Vec::new();
    let started = std::time::Instant::now();
    let outcome = execute(&Action::Upscale(2), std::slice::from_ref(&input), ConflictPolicy::Ask, &tools, &fx.trash(), &|| false, &mut |p| {
        seen.push((p.bytes_done, p.bytes_total))
    })
    .unwrap();
    seen.dedup();
    eprintln!("upscale video: {:?}, progress {seen:?}", started.elapsed());
    assert_eq!((outcome.completed, &outcome.failed), (1, &Vec::new()));
    let said = real_streams(&tools, &dir.join("4-original-2x.mp4"));
    eprintln!("{said}");
    assert!(said.contains("codec_name=h264|codec_type=video|width=640|height=360|nb_read_frames=90"), "{said}");
    assert!(said.contains("codec_name=aac|codec_type=audio"), "{said}");
    assert!(seen.iter().any(|(done, total)| *done > 0 && done < total), "no progress by frames: {seen:?}");
    assert!(!blocks.exists(), "the blocks folder stayed: {}", blocks.display());
}
