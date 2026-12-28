//! "Upscale 2×" on a video, in blocks of [`BLOCK`] frames: a block's frames
//! are drawn, upscaled on the GPU with the light model, encoded and deleted,
//! so the disk holds the pictures of one block at a time. Encoded blocks wait
//! in `~/.cache/quack/ampliar/<key>/` (the key comes from the video's path,
//! size and time), so running it again resumes at the first block missing.
//! At the end the blocks are joined, the original sound goes back in, and
//! the folder goes once the result is published.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::run::{lock_in, output_of, run_step, sweep};
use super::{lower_ext, os, Action, FileClass, Meter, Step, Tools, UPSCALE_TILE};
use crate::fsutil::remove_tree;

/// Frames in a block.
pub const BLOCK: u64 = 240;
/// The light model: Remacri on a video takes ~3,5 h per minute of 1080p.
pub const VIDEO_MODEL: &str = "upscayl-lite-4x";
/// Encoded blocks are named after their number: `bloco-00000.mp4`.
const BLOCK_PREFIX: &str = "bloco-";
/// A block's frames as drawn, and as upscaled.
const FRAMES: &str = "quadros";
const UPSCALED: &str = "ampliados";
const FRAME_NAMES: &str = "%06d.png";
/// The blocks in order, as ffmpeg's concat reads them.
const LIST: &str = "lista.txt";
/// Part of the key: blocks made with other settings are never mixed in.
const SETTINGS: &str = "ampliar-video v1: upscayl-lite-4x 2x, x264 crf 18 medium";
/// A video's blocks nobody came back to in this long are deleted.
const FORGOTTEN: Duration = Duration::from_secs(14 * 24 * 3600);
/// Sound an MP4 carries as it is and players play; anything else becomes AAC.
const MP4_SOUND: [&str; 7] = ["aac", "mp3", "alac", "ac3", "eac3", "opus", "flac"];
/// Seconds decoded before a block: the frame on screen when it starts may
/// have begun earlier (a video whose frames come unevenly).
const LEAD: f64 = 2.0;
/// HDR to SDR: the pictures upscayl takes have 8 bits and no HDR.
const TONEMAP: &str = "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=full";

/// "Upscale 2×" on a video, which goes in blocks; Upscale on a picture does not.
pub fn upscales_video(action: &Action, input: &Path) -> bool {
    *action == Action::Upscale(2) && FileClass::of_path(input) == Some(FileClass::Video)
}

/// What the blocks need to know of a video, from [`video_probe`].
#[derive(Clone, Debug, PartialEq)]
pub struct VideoInfo {
    /// Frames per second as ffprobe writes it ("30000/1001").
    pub rate: String,
    pub fps: f64,
    /// About how many frames, for the progress: the end is where a block
    /// draws none.
    pub frames: u64,
    pub colors: Colors,
}

/// The color matrix a video's frames are read and written back with, and the
/// tags the result carries: the same as the original, so it looks the same.
/// HDR is the exception: it comes out SDR (BT.709).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Colors {
    /// For ffmpeg's scale filter: "bt709", "bt601" or "bt2020".
    pub matrix: &'static str,
    pub space: String,
    pub primaries: String,
    pub transfer: String,
    /// HDR (PQ or HLG), mapped to SDR as its frames are drawn.
    pub tonemap: bool,
}

impl Default for VideoInfo {
    /// A stand-in, for the steps that only name their programs.
    fn default() -> Self {
        Self { rate: "30/1".into(), fps: 30.0, frames: 0, colors: colors(None, None, None, 1080) }
    }
}

/// Asks ffprobe what [`video_info`] reads.
pub fn video_probe(input: &Path, tools: &Tools) -> Step {
    let entries = "stream=avg_frame_rate,r_frame_rate,nb_frames,height,color_space,color_primaries,color_transfer:format=duration";
    Step {
        argv: os(&[&tools.ffprobe, &"-v", &"error", &"-select_streams", &"V:0", &"-show_entries", &entries, &"-of", &"default=nw=1", &input]),
        meter: Meter::Whole,
    }
}

/// Asks ffprobe the codec of each sound (one per line).
pub fn sound_probe(input: &Path, tools: &Tools) -> Step {
    Step {
        argv: os(&[&tools.ffprobe, &"-v", &"error", &"-select_streams", &"a", &"-show_entries", &"stream=codec_name", &"-of", &"default=nw=1:nk=1", &input]),
        meter: Meter::Whole,
    }
}

/// Counts a video's frames by reading (not decoding) it all: for one whose
/// header says neither how many nor how long.
pub fn packets_probe(input: &Path, tools: &Tools) -> Step {
    Step {
        argv: os(&[&tools.ffprobe, &"-v", &"error", &"-select_streams", &"V:0", &"-count_packets", &"-show_entries", &"stream=nb_read_packets", &"-of", &"default=nw=1:nk=1", &input]),
        meter: Meter::Whole,
    }
}

/// The codecs in [`sound_probe`]'s answer, or `None` when it has a line
/// that is no codec's name (ffprobe complaining): then nothing is sure.
pub fn sound_codecs(probe: &str) -> Option<Vec<&str>> {
    let names = probe.lines().map(str::trim).filter(|line| !line.is_empty());
    names.map(|name| name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_').then_some(name)).collect()
}

/// Whether the sound goes in as it is: only when ffprobe named every
/// track and an MP4 plays them all. In doubt, AAC: it never fails.
fn copies_sound(probe: Option<&str>) -> bool {
    probe.and_then(sound_codecs).is_some_and(|codecs| codecs.iter().all(|codec| MP4_SOUND.contains(codec)))
}

/// Reads [`video_probe`]'s answer ("key=value" lines); `None` with no frame rate.
pub fn video_info(probe: &str) -> Option<VideoInfo> {
    let field = |key: &str| {
        probe
            .lines()
            .find_map(|line| line.trim().strip_prefix(key)?.strip_prefix('='))
            .map(str::trim)
            .filter(|value| !value.is_empty() && !matches!(*value, "N/A" | "unknown" | "reserved"))
    };
    let fps_of = |rate: &str| {
        let (num, den) = rate.split_once('/').unwrap_or((rate, "1"));
        let (num, den) = (num.parse::<f64>().ok()?, den.parse::<f64>().ok()?);
        Some(num / den).filter(|fps| fps.is_finite() && *fps > 0.0 && *fps <= 1000.0)
    };
    let (rate, fps) = ["avg_frame_rate", "r_frame_rate"].iter().find_map(|key| {
        let rate = field(key)?;
        Some((rate.to_string(), fps_of(rate)?))
    })?;
    let duration = field("duration").and_then(|d| d.parse::<f64>().ok()).filter(|d| d.is_finite() && *d > 0.0);
    let frames = field("nb_frames")
        .and_then(|n| n.parse::<u64>().ok())
        .filter(|n| *n > 0)
        .or_else(|| duration.map(|d| (d * fps).ceil() as u64))
        .unwrap_or(0);
    let height = field("height").and_then(|h| h.parse::<u32>().ok()).unwrap_or(0);
    let colors = colors(field("color_space"), field("color_primaries"), field("color_transfer"), height);
    Some(VideoInfo { rate, fps, frames, colors })
}

/// The original's own matrix and tags; what it leaves out, a player would
/// guess the same way: BT.709 from 720 lines up, BT.601 below. HDR becomes
/// SDR BT.709.
fn colors(space: Option<&str>, primaries: Option<&str>, transfer: Option<&str>, height: u32) -> Colors {
    if matches!(transfer, Some("smpte2084" | "arib-std-b67")) {
        let tag = || "bt709".to_string();
        return Colors { matrix: "bt709", space: tag(), primaries: tag(), transfer: tag(), tonemap: true };
    }
    let matrix = match space {
        Some("bt709") => "bt709",
        Some("bt470bg" | "smpte170m") => "bt601",
        Some(space) if space.starts_with("bt2020") => "bt2020",
        _ if height >= 720 => "bt709",
        _ => "bt601",
    };
    let (space_tag, primaries_tag, transfer_tag) = match matrix {
        "bt709" => ("bt709", "bt709", "bt709"),
        "bt2020" => ("bt2020nc", "bt2020", "bt709"),
        _ => ("smpte170m", "smpte170m", "smpte170m"),
    };
    // A tag ffprobe names but the matrix ignores ("bt2020c") stays as the original says.
    let space = space.filter(|space| matches!(*space, "bt709" | "bt470bg" | "smpte170m" | "bt2020nc" | "bt2020c"));
    Colors {
        matrix,
        space: space.unwrap_or(space_tag).to_string(),
        primaries: primaries.unwrap_or(primaries_tag).to_string(),
        transfer: transfer.unwrap_or(transfer_tag).to_string(),
        tonemap: false,
    }
}

/// The name of block `block`: "bloco-00012.mp4".
pub fn block_name(block: u64) -> String {
    format!("{BLOCK_PREFIX}{block:05}.mp4")
}

/// While it is written: never taken for a finished block.
fn partial_name(block: u64) -> String {
    format!("{BLOCK_PREFIX}{block:05}.parcial.mp4")
}

/// The steps of block `block` of the video `input` (a name in the blocks'
/// folder, where they run): draw up to [`BLOCK`] frames into `quadros/`,
/// upscale them into `ampliados/`, encode those into the partial block.
/// The frames are those on screen at each tick of one grid for the whole
/// video, `n / rate` from the start of the file (the sound's clock too):
/// a block anchors the grid at its first tick, never at a frame it found,
/// so blocks meet without a frame twice or missing, whatever the container
/// rounds its times to or however unevenly the frames come.
pub fn upscale_block(input: &Path, info: &VideoInfo, block: u64, tools: &Tools) -> [Step; 3] {
    let start = block * BLOCK;
    let quiet = os(&[&tools.ffmpeg, &"-hide_banner", &"-nostdin", &"-loglevel", &"error", &"-nostats", &"-progress", &"pipe:1"]);
    let colors = &info.colors;
    let at = start as f64 / info.fps;
    let mut draw = quiet.clone();
    if start > 0 {
        // Quick to the keyframe before, decoding from a little earlier.
        draw.extend(os(&[&"-ss", &format!("{:.6}", (at - LEAD).max(0.0))]));
    }
    // The file's own times, from its start: the grid stays where it is.
    draw.extend(os(&[&"-copyts", &"-start_at_zero"]));
    let grid = format!("fps=fps={}:start_time={at:.6}", info.rate);
    let read = if colors.tonemap {
        format!("{grid},{TONEMAP},format=rgb24")
    } else {
        format!("{grid},scale=in_color_matrix={}:in_range=auto,format=rgb24", colors.matrix)
    };
    let frames = Path::new(FRAMES).join(FRAME_NAMES);
    draw.extend(os(&[
        &"-i",
        &input,
        &"-map",
        &"0:V:0",
        &"-vf",
        &read,
        &"-fps_mode",
        &"passthrough",
        &"-frames:v",
        &BLOCK.to_string(),
        &"-threads",
        &"8",
        &frames,
    ]));
    let upscale = os(&[
        &tools.upscayl,
        &"-i",
        &FRAMES,
        &"-o",
        &UPSCALED,
        &"-s",
        &"2",
        &"-m",
        &tools.upscayl_models,
        &"-n",
        &VIDEO_MODEL,
        &"-t",
        &UPSCALE_TILE,
        &"-f",
        &"png",
        &"-v",
    ]);
    let write = format!("scale=out_color_matrix={}:out_range=tv,format=yuv420p", colors.matrix);
    let mut encode = quiet;
    encode.extend(os(&[
        &"-framerate",
        &info.rate,
        &"-i",
        &Path::new(UPSCALED).join(FRAME_NAMES),
        &"-vf",
        &write,
        &"-c:v",
        &"libx264",
        &"-crf",
        &"18",
        &"-preset",
        &"medium",
        &"-colorspace",
        &colors.space,
        &"-color_primaries",
        &colors.primaries,
        &"-color_trc",
        &colors.transfer,
        &"-color_range",
        &"tv",
        &"-threads",
        &"8",
        &partial_name(block),
    ]));
    let frames = Meter::Frames { total: BLOCK };
    [
        Step { argv: draw, meter: frames.clone() },
        Step { argv: upscale, meter: frames.clone() },
        Step { argv: encode, meter: frames },
    ]
}

/// Joins the blocks listed in `list` with the original sound of `input`
/// into `out`: the picture as it is, the sound as it is when an MP4 plays
/// it (else AAC), and the original's notes (date, place).
pub fn upscale_join(list: &Path, input: &Path, out: &Path, copy_sound: bool, tools: &Tools) -> Step {
    let mut argv = os(&[&tools.ffmpeg, &"-hide_banner", &"-nostdin", &"-loglevel", &"error", &"-nostats"]);
    argv.extend(os(&[&"-f", &"concat", &"-i", &list, &"-i", &input, &"-map", &"0:v:0", &"-map", &"1:a?", &"-map_metadata", &"1"]));
    argv.extend(os(&[&"-c:v", &"copy"]));
    if copy_sound {
        argv.extend(os(&[&"-c:a", &"copy"]));
    } else {
        argv.extend(os(&[&"-c:a", &"aac", &"-b:a", &"192k"]));
    }
    argv.extend(os(&[&"-movflags", &"+faststart", &"-threads", &"8", &out]));
    Step { argv, meter: Meter::Whole }
}

/// What `steps` answers for a video: every program the action runs, for
/// the check of what this machine lacks. The runner builds the real ones.
pub fn upscale_video_steps(input: &Path, out: &Path, tools: &Tools) -> Vec<Step> {
    let mut steps = vec![video_probe(input, tools)];
    steps.extend(upscale_block(Path::new("entrada.mp4"), &VideoInfo::default(), 0, tools));
    steps.push(upscale_join(Path::new(LIST), input, out, true, tools));
    steps
}

/// A frame upscayl has finished (`-v`): "quadros/000001.png -> ampliados/000001.png done".
pub fn upscayl_done(line: &str) -> bool {
    let line = line.trim_end();
    line.ends_with(" done") && line.contains(" -> ")
}

/// The folder a video's blocks wait in: the same while the video is, a new
/// one once it changes (another size or time) or the settings do.
pub fn blocks_key(input: &Path, meta: &fs::Metadata) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(SETTINGS.as_bytes());
    hasher.update(&[0]);
    hasher.update(input.as_os_str().as_encoded_bytes());
    hasher.update(&[0]);
    hasher.update(&meta.len().to_le_bytes());
    hasher.update(&meta.mtime().to_le_bytes());
    hasher.update(&meta.mtime_nsec().to_le_bytes());
    hasher.finalize().to_hex()[..32].to_string()
}

/// The first block not made yet.
fn first_missing(dir: &Path) -> u64 {
    (0..).find(|block| !dir.join(block_name(*block)).is_file()).unwrap_or(0)
}

/// Empties the folders of a block's frames.
fn clear_frames(dir: &Path) -> io::Result<()> {
    remove_tree(&dir.join(FRAMES))?;
    remove_tree(&dir.join(UPSCALED))
}

fn count_files(dir: &Path) -> u64 {
    fs::read_dir(dir).map_or(0, |entries| entries.flatten().count() as u64)
}

/// A video's finished blocks, locked by the run that made them until the
/// result is in place: then [`Blocks::finish`] deletes them.
pub(super) struct Blocks {
    dir: PathBuf,
    _lock: fs::File,
}

impl Blocks {
    pub(super) fn finish(self) {
        // Still locked: nobody starts on the folder while it goes.
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Upscales the video `input` (its own path, absolute) into `out`, a name
/// in the working folder `stage`, where `staged` (the video) is read for
/// its sound. Says how far it is in frames. A cancel kills the program of
/// the moment and keeps the blocks done; gives them, to delete once the
/// result is in place.
pub(super) fn upscale_video(
    input: &Path,
    staged: &Path,
    out: &Path,
    stage: &Path,
    tools: &Tools,
    cancelled: &dyn Fn() -> bool,
    report: &mut dyn FnMut(u64, u64),
) -> io::Result<Blocks> {
    let mut info = output_of(&video_probe(staged, tools), stage, cancelled)?
        .as_deref()
        .and_then(video_info)
        .ok_or_else(|| io::Error::other(tr!("Could not read the video", "Não deu para ler o vídeo")))?;
    if info.frames == 0 {
        let counted = output_of(&packets_probe(staged, tools), stage, cancelled)?;
        info.frames = counted.and_then(|text| text.lines().find_map(|line| line.trim().parse().ok())).unwrap_or(0);
    }
    let copy_sound = copies_sound(output_of(&sound_probe(staged, tools), stage, cancelled)?.as_deref());

    let meta = fs::metadata(input)?;
    fs::create_dir_all(&tools.blocks)?;
    sweep(&tools.blocks, "", FORGOTTEN);
    let dir = tools.blocks.join(blocks_key(input, &meta));
    fs::create_dir_all(&dir)?;
    let lock = lock_in(&dir).map_err(|_| io::Error::other(tr!("This video is already being upscaled", "Este vídeo já está sendo ampliado")))?;
    // The blocks' programs run in their folder and read the video by a
    // short name: the folder of the frames is a pattern ("%06d") to ffmpeg.
    let ext = lower_ext(input);
    let link = PathBuf::from(if ext.is_empty() { "entrada".to_string() } else { format!("entrada.{ext}") });
    remove_tree(&dir.join(&link))?;
    std::os::unix::fs::symlink(input, dir.join(&link))?;

    let total = info.frames.max(1);
    // Never full before the end: the count is only about.
    let shown = |done: u64| done.min(total - 1);
    let mut block = first_missing(&dir);
    let mut done = block * BLOCK;
    report(shown(done), total);
    loop {
        if cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, tr!("Operation canceled", "Operação cancelada")));
        }
        clear_frames(&dir)?;
        remove_tree(&dir.join(partial_name(block)))?;
        let base = done;
        let made = run_block(&upscale_block(&link, &info, block, tools), &dir, block, cancelled, &mut |upscaled| {
            report(shown(base + upscaled), total)
        });
        // The frames go whatever happened: a block's are gigabytes.
        let cleared = clear_frames(&dir);
        let made = made?;
        cleared?;
        if made == 0 {
            break;
        }
        done += made;
        block += 1;
    }
    if block == 0 {
        let _ = fs::remove_dir_all(&dir);
        return Err(io::Error::other(tr!("The video has no frames", "O vídeo não tem quadros")));
    }
    let list: String = (0..block).map(|block| format!("file '{}'\n", block_name(block))).collect();
    fs::write(dir.join(LIST), list)?;
    run_step(&upscale_join(&dir.join(LIST), staged, out, copy_sound, tools), stage, cancelled, &mut |_| {})?;
    report(total, total);
    Ok(Blocks { dir, _lock: lock })
}

/// Makes block `block` from its `steps` in `dir`: the frames it drew (none
/// past the end), telling `upscaled` each frame upscayl finishes.
fn run_block(
    steps: &[Step; 3],
    dir: &Path,
    block: u64,
    cancelled: &dyn Fn() -> bool,
    upscaled: &mut dyn FnMut(u64),
) -> io::Result<u64> {
    let [draw, upscale, encode] = steps;
    fs::create_dir(dir.join(FRAMES))?;
    fs::create_dir(dir.join(UPSCALED))?;
    run_step(draw, dir, cancelled, &mut |_| {})?;
    let frames = count_files(&dir.join(FRAMES));
    if frames == 0 {
        return Ok(0);
    }
    let mut count = 0;
    run_step(upscale, dir, cancelled, &mut |line| {
        if upscayl_done(line) {
            count += 1;
            upscaled(count.min(frames));
        }
    })?;
    if count_files(&dir.join(UPSCALED)) < frames {
        return Err(io::Error::other(tr!("upscayl did not upscale every frame", "O upscayl não ampliou todos os quadros")));
    }
    // Room on the disk before the encoder runs.
    fs::remove_dir_all(dir.join(FRAMES))?;
    run_step(encode, dir, cancelled, &mut |_| {})?;
    fs::rename(dir.join(partial_name(block)), dir.join(block_name(block)))?;
    Ok(frames)
}
