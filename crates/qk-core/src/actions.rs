//! Quick actions: what the item menu offers for a picture, a video, a sound
//! or a PDF, what each is called, where its results land and which programs
//! make them. The catalog is pure; [`execute`] runs one, on a worker.

use std::ffi::{OsStr, OsString};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use crate::format::{is_audio, is_magick_picture, is_native_picture, is_video};

mod run;
mod video;

pub use run::{conflicts, execute, execute_observed, run_step};
pub use video::{
    block_name, blocks_key, packets_probe, sound_codecs, sound_probe, upscale_block, upscale_join, upscales_video,
    upscayl_done, video_info, video_probe, Colors, VideoInfo, BLOCK, VIDEO_MODEL,
};

/// The kinds of file the actions know.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum FileClass {
    Image,
    Video,
    Audio,
    Pdf,
}

impl FileClass {
    /// From a lower-case extension without the dot.
    pub fn of(ext: &str) -> Option<Self> {
        if is_native_picture(ext) || is_magick_picture(ext) {
            Some(Self::Image)
        } else if is_video(ext) {
            Some(Self::Video)
        } else if is_audio(ext) {
            Some(Self::Audio)
        } else if ext == "pdf" {
            Some(Self::Pdf)
        } else {
            None
        }
    }

    pub fn of_path(path: &Path) -> Option<Self> {
        Self::of(&lower_ext(path))
    }

    /// "1 image", "12 videos".
    pub fn count(self, n: usize) -> String {
        let (one, many) = match self {
            Self::Image => (tr!("image", "imagem"), tr!("images", "imagens")),
            Self::Video => (tr!("video", "vídeo"), tr!("videos", "vídeos")),
            Self::Audio => (tr!("audio file", "áudio"), tr!("audio files", "áudios")),
            Self::Pdf => ("PDF", "PDFs"),
        };
        format!("{n} {}", if n == 1 { one } else { many })
    }

    /// A Portuguese participle agreeing with the noun: "convertidas",
    /// "convertido". English ones never change, so there it adds nothing.
    fn agree(self, stem: &str, n: usize) -> String {
        if !crate::lang::pt() {
            return String::new();
        }
        let ending = match (self == Self::Image, n == 1) {
            (true, true) => "a",
            (true, false) => "as",
            (false, true) => "o",
            (false, false) => "os",
        };
        format!("{stem}{ending}")
    }
}

/// The extension in lower case ("" when there is none).
pub fn lower_ext(path: &Path) -> String {
    path.extension().map(|ext| ext.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Format {
    Jpeg,
    Png,
    Webp,
    Avif,
    Pdf,
    Mp4,
    Gif,
    Mp3,
    Flac,
    Ogg,
    /// One PNG per page, in a folder.
    PngPages,
    Cbz,
}

impl Format {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png | Self::PngPages => "png",
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Pdf => "pdf",
            Self::Mp4 => "mp4",
            Self::Gif => "gif",
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
            Self::Ogg => "ogg",
            Self::Cbz => "cbz",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::Webp => "WebP",
            Self::Avif => "AVIF",
            Self::Pdf => "PDF",
            Self::Mp4 => "MP4",
            Self::Gif => "GIF",
            Self::Mp3 => "MP3",
            Self::Flac => "FLAC",
            Self::Ogg => "OGG",
            Self::PngPages => tr!("PNG images", "imagens PNG"),
            Self::Cbz => "CBZ",
        }
    }

    /// The file is already in this format: converting it would change nothing.
    fn is(self, ext: &str) -> bool {
        match self {
            Self::Jpeg => matches!(ext, "jpg" | "jpeg" | "jpe" | "jfif"),
            Self::Mp4 => matches!(ext, "mp4" | "m4v"),
            Self::Ogg => matches!(ext, "ogg" | "oga"),
            Self::PngPages => false,
            other => ext == other.ext(),
        }
    }

    fn sound(self) -> bool {
        matches!(self, Self::Mp3 | Self::Flac | Self::Ogg)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Action {
    To(Format),
    Compress1920,
    OptimizeLossless,
    WebpLossless,
    Thumb256,
    AdFormats,
    WhiteBorder,
    /// 2 or 4.
    Upscale(u8),
    RemoveBackground,
    CopyText,
    StripMetadata,
    VideoCompress,
    VideoProxy,
    Normalize,
    Transcribe,
    PdfCompress,
    PdfMerge,
    /// Pages as typed: "1-3, 7".
    PdfExtract(String),
}

/// The two submenus of the item menu; each inner list is a group between dividers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActionMenu {
    pub convert: Vec<Vec<Action>>,
    pub more: Vec<Vec<Action>>,
}

/// What the menu offers for `count` items of `class`, the clicked one with
/// extension `ext` (lower case); `transcribes`: see [`transcribes`].
pub fn menu(class: FileClass, ext: &str, count: usize, transcribes: bool) -> ActionMenu {
    use Action::*;
    let to = |formats: &[Format]| -> Vec<Action> {
        formats.iter().filter(|f| !f.is(ext)).map(|f| To(*f)).collect()
    };
    let groups = |mut groups: Vec<Vec<Action>>| {
        groups.iter_mut().for_each(|group| group.retain(|action| transcribes || *action != Transcribe));
        groups.retain(|group| !group.is_empty());
        groups
    };
    match class {
        FileClass::Image => {
            let mut tune = vec![Compress1920];
            if matches!(ext, "jpg" | "jpeg" | "jpe" | "jfif" | "png") {
                tune.push(OptimizeLossless);
            }
            tune.extend([WebpLossless, Thumb256, AdFormats, WhiteBorder]);
            ActionMenu {
                convert: groups(vec![to(&[Format::Jpeg, Format::Png, Format::Webp, Format::Avif]), vec![To(Format::Pdf)]]),
                more: groups(vec![vec![Upscale(2), Upscale(4), RemoveBackground], tune, vec![CopyText, StripMetadata]]),
            }
        }
        FileClass::Video => ActionMenu {
            convert: groups(vec![to(&[Format::Mp4, Format::Gif]), vec![To(Format::Mp3), To(Format::Flac), To(Format::Ogg)]]),
            more: groups(vec![vec![VideoCompress, VideoProxy, AdFormats, Upscale(2)], vec![Transcribe, StripMetadata]]),
        },
        FileClass::Audio => ActionMenu {
            convert: groups(vec![to(&[Format::Mp3, Format::Flac, Format::Ogg])]),
            more: groups(vec![vec![Normalize, Transcribe, StripMetadata]]),
        },
        FileClass::Pdf => ActionMenu {
            convert: groups(vec![vec![To(Format::PngPages), To(Format::Cbz)]]),
            more: groups(vec![vec![
                PdfCompress,
                CopyText,
                if count > 1 { PdfMerge } else { PdfExtract(String::new()) },
            ]]),
        },
    }
}

impl Action {
    /// Many inputs, one result: the selected pictures in one PDF, or PDFs joined.
    pub fn merges(&self, count: usize) -> bool {
        matches!(self, Self::PdfMerge) || (*self == Self::To(Format::Pdf) && count > 1)
    }

    /// The result replaces the original (which goes to the trash).
    pub fn in_place(&self) -> bool {
        matches!(self, Self::OptimizeLossless | Self::StripMetadata)
    }

    /// The menu row for `count` items of `class`.
    pub fn label(&self, class: FileClass, count: usize) -> String {
        match self {
            Self::To(Format::Pdf) if count > 1 => tr!("Combine into PDF", "Juntar em PDF").into(),
            Self::To(Format::PngPages) => tr!("PNG images", "Imagens PNG").into(),
            Self::To(format) if format.sound() && class == FileClass::Video => trf!("{} audio", "Áudio {}", format.name()),
            Self::To(format) => format.name().into(),
            Self::Compress1920 => tr!("Compress to 1920 px", "Comprimir até 1920 px").into(),
            Self::OptimizeLossless => tr!("Optimize losslessly", "Otimizar sem perda").into(),
            Self::WebpLossless => tr!("Lossless WebP", "WebP sem perda").into(),
            Self::Thumb256 => tr!("256 px thumbnail", "Miniatura 256 px").into(),
            Self::AdFormats => tr!("Ad formats", "Formatos de anúncio").into(),
            Self::WhiteBorder => tr!("White border", "Borda branca").into(),
            Self::Upscale(factor) => trf!("Upscale {factor}×", "Ampliar {factor}×"),
            Self::RemoveBackground => tr!("Remove background", "Remover fundo").into(),
            Self::CopyText => tr!("Copy text", "Copiar texto").into(),
            Self::StripMetadata => tr!("Remove metadata", "Remover metadados").into(),
            Self::VideoCompress | Self::PdfCompress => tr!("Compress", "Comprimir").into(),
            Self::VideoProxy => tr!("Editing proxy (720p)", "Cópia leve para editar (720p)").into(),
            Self::Normalize => tr!("Normalize volume", "Normalizar volume").into(),
            Self::Transcribe => tr!("Transcribe", "Transcrever").into(),
            Self::PdfMerge => tr!("Merge PDFs", "Juntar PDFs").into(),
            Self::PdfExtract(_) => tr!("Extract pages…", "Extrair páginas…").into(),
        }
    }

    /// The panel's title while it runs: "Converting 12 images to WebP".
    pub fn title(&self, class: FileClass, n: usize) -> String {
        let items = class.count(n);
        match self {
            Self::To(Format::Pdf) if n > 1 => trf!("Combining {items} into a PDF", "Juntando {items} em PDF"),
            Self::To(Format::PngPages) => trf!("Converting {items} to PNG images", "Convertendo {items} em imagens PNG"),
            Self::To(format) => trf!("Converting {items} to {}", "Convertendo {items} para {}", format.name()),
            Self::Compress1920 | Self::VideoCompress | Self::PdfCompress => trf!("Compressing {items}", "Comprimindo {items}"),
            Self::OptimizeLossless => trf!("Optimizing {items}", "Otimizando {items}"),
            Self::WebpLossless => trf!("Converting {items} to lossless WebP", "Convertendo {items} para WebP sem perda"),
            Self::Thumb256 => trf!("Making thumbnails of {items}", "Criando miniaturas de {items}"),
            Self::AdFormats => trf!("Making ad formats of {items}", "Criando formatos de anúncio de {items}"),
            Self::WhiteBorder => trf!("Adding a white border to {items}", "Pondo borda branca em {items}"),
            Self::Upscale(factor) => trf!("Upscaling {items} {factor}×", "Ampliando {items} {factor}×"),
            Self::RemoveBackground => trf!("Removing the background of {items}", "Removendo o fundo de {items}"),
            Self::CopyText => trf!("Reading the text of {items}", "Lendo o texto de {items}"),
            Self::StripMetadata => trf!("Removing metadata from {items}", "Removendo metadados de {items}"),
            Self::VideoProxy => trf!("Making a proxy of {items}", "Criando cópia leve de {items}"),
            Self::Normalize => trf!("Normalizing the volume of {items}", "Normalizando o volume de {items}"),
            Self::Transcribe => trf!("Transcribing {items}", "Transcrevendo {items}"),
            Self::PdfMerge => trf!("Merging {items}", "Juntando {items}"),
            Self::PdfExtract(_) => trf!("Extracting pages from {items}", "Extraindo páginas de {items}"),
        }
    }

    /// The toast once done: "12 images converted to WebP".
    pub fn done(&self, class: FileClass, n: usize) -> String {
        let items = class.count(n);
        let agree = |stem: &str| class.agree(stem, n);
        match self {
            Self::To(Format::Pdf) if n > 1 => trf!("PDF made from {items}", "PDF criado com {items}"),
            Self::To(Format::PngPages) => trf!("{items} converted{} to PNG images", "{items} {} em imagens PNG", agree("convertid")),
            Self::To(format) => trf!("{items} converted{} to {}", "{items} {} para {}", agree("convertid"), format.name()),
            Self::Compress1920 | Self::VideoCompress | Self::PdfCompress => trf!("{items} compressed{}", "{items} {}", agree("comprimid")),
            Self::OptimizeLossless => trf!("{items} optimized{}", "{items} {}", agree("otimizad")),
            Self::WebpLossless => trf!("{items} converted{} to lossless WebP", "{items} {} para WebP sem perda", agree("convertid")),
            Self::Thumb256 => trf!("Thumbnails made for {items}", "Miniaturas criadas para {items}"),
            Self::AdFormats => trf!("Ad formats made for {items}", "Formatos de anúncio criados para {items}"),
            Self::WhiteBorder => trf!("White border added to {items}", "Borda branca em {items}"),
            Self::Upscale(factor) => trf!("{items} upscaled{} {factor}×", "{items} {} {factor}×", agree("ampliad")),
            Self::RemoveBackground => trf!("Background removed from {items}", "Fundo removido de {items}"),
            Self::CopyText => tr!("Text copied", "Texto copiado").into(),
            Self::StripMetadata => trf!("Metadata removed from {items}", "Metadados removidos de {items}"),
            Self::VideoProxy => trf!("Proxy made for {items}", "Cópia leve criada para {items}"),
            Self::Normalize => trf!("Volume normalized in {items}", "Volume normalizado em {items}"),
            Self::Transcribe => trf!("{items} transcribed{}", "{items} {}", agree("transcrit")),
            Self::PdfMerge => trf!("{items} merged{}", "{items} {}", agree("juntad")),
            Self::PdfExtract(_) => tr!("Pages extracted", "Páginas extraídas").into(),
        }
    }

    /// One word for the operation, as `OpRequest::verb` gives it.
    pub fn verb(&self) -> &'static str {
        match self {
            Self::To(_) | Self::WebpLossless => tr!("Converting", "Convertendo"),
            Self::Compress1920 | Self::VideoCompress | Self::PdfCompress => tr!("Compressing", "Comprimindo"),
            Self::OptimizeLossless => tr!("Optimizing", "Otimizando"),
            Self::Thumb256 | Self::AdFormats | Self::VideoProxy => tr!("Creating", "Criando"),
            Self::WhiteBorder => tr!("Adding border", "Pondo borda"),
            Self::Upscale(_) => tr!("Upscaling", "Ampliando"),
            Self::RemoveBackground | Self::StripMetadata => tr!("Removing", "Removendo"),
            Self::CopyText => tr!("Reading the text", "Lendo o texto"),
            Self::Normalize => tr!("Normalizing", "Normalizando"),
            Self::Transcribe => tr!("Transcribing", "Transcrevendo"),
            Self::PdfMerge => tr!("Merging", "Juntando"),
            Self::PdfExtract(_) => tr!("Extracting pages", "Extraindo páginas"),
        }
    }
}

/// `dir/stem + suffix + .ext`, keeping the stem's bytes.
fn named(input: &Path, suffix: &str, ext: &str) -> PathBuf {
    let dir = input.parent().unwrap_or(Path::new(""));
    let mut name = input.file_stem().unwrap_or(OsStr::new(tr!("file", "arquivo"))).to_os_string();
    name.push(suffix);
    if !ext.is_empty() {
        name.push(".");
        name.push(ext);
    }
    dir.join(name)
}

/// The input's own extension when the result can be written in it, else `fallback`.
fn writable_ext(input: &Path, fallback: &'static str) -> String {
    let ext = lower_ext(input);
    if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp") { ext } else { fallback.to_string() }
}

/// Where the results of `action` on `input` land, beside it. In-place
/// actions answer the input itself; reading text answers nothing.
pub fn outputs(action: &Action, input: &Path) -> Vec<PathBuf> {
    let video = FileClass::of_path(input) == Some(FileClass::Video);
    match action {
        Action::To(Format::PngPages) => vec![named(input, tr!(" (pages)", " (páginas)"), "")],
        Action::To(format) => vec![named(input, "", format.ext())],
        Action::Compress1920 => vec![named(input, "-1920", &writable_ext(input, "jpg"))],
        Action::OptimizeLossless | Action::StripMetadata => vec![input.to_path_buf()],
        Action::WebpLossless => vec![named(input, tr!("-lossless", "-sem-perda"), "webp")],
        Action::Thumb256 => vec![named(input, "-256", "png")],
        Action::AdFormats => {
            let ext = if video { "mp4" } else { "jpg" };
            ["-1x1", "-4x5", "-9x16"].iter().map(|suffix| named(input, suffix, ext)).collect()
        }
        Action::WhiteBorder => vec![named(input, tr!("-border", "-borda"), &writable_ext(input, "png"))],
        Action::Upscale(factor) => vec![named(input, &format!("-{factor}x"), if video { "mp4" } else { "png" })],
        Action::RemoveBackground => vec![named(input, tr!("-no-background", "-sem-fundo"), "png")],
        Action::CopyText => Vec::new(),
        Action::VideoCompress => vec![named(input, tr!("-compressed", "-comprimido"), "mp4")],
        Action::VideoProxy => vec![named(input, "-proxy", "mp4")],
        Action::Normalize => vec![named(input, tr!("-normalized", "-normalizado"), "flac")],
        Action::Transcribe => vec![named(input, "", "txt"), named(input, "", "srt")],
        Action::PdfCompress => vec![named(input, tr!("-compressed", "-comprimido"), "pdf")],
        Action::PdfMerge => vec![input.parent().unwrap_or(Path::new("")).join(merged_pdfs())],
        Action::PdfExtract(spec) => vec![named(input, &format!(" (p. {})", page_label(spec)), "pdf")],
    }
}

/// What "Combine into PDF" names the PDF of many pictures.
fn merged_pictures() -> &'static str {
    tr!("Images.pdf", "Imagens.pdf")
}

/// What "Merge PDFs" names the joined PDF.
fn merged_pdfs() -> &'static str {
    tr!("Merged PDFs.pdf", "PDFs juntos.pdf")
}

/// The one result of a merging action, in the first input's folder.
pub fn merged_output(action: &Action, inputs: &[PathBuf]) -> Option<PathBuf> {
    let dir = inputs.first()?.parent()?;
    match action {
        Action::To(Format::Pdf) if inputs.len() > 1 => Some(dir.join(merged_pictures())),
        Action::PdfMerge => Some(dir.join(merged_pdfs())),
        _ => None,
    }
}

/// The most pages "Extract pages" takes in all: each one is an argument.
const MOST_PAGES: u64 = 10_000;

/// Page ranges as typed ("1-3, 7"), each 1-based and in order; `None` when
/// something in it is not a page or a range, or it asks for more pages than
/// any PDF this is for has.
pub fn pages(spec: &str) -> Option<Vec<RangeInclusive<u32>>> {
    let mut ranges = Vec::new();
    let mut count = 0u64;
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (from, to) = match part.split_once('-') {
            Some((from, to)) => (from.trim().parse().ok()?, to.trim().parse().ok()?),
            None => {
                let page = part.parse().ok()?;
                (page, page)
            }
        };
        count += u64::from(to).checked_sub(u64::from(from))? + 1;
        if from == 0 || count > MOST_PAGES {
            return None;
        }
        ranges.push(from..=to);
    }
    (!ranges.is_empty()).then_some(ranges)
}

/// "1 -3,7" as "1-3, 7", for the result's name: rebuilt from the parsed
/// ranges, so nothing typed (a "/" above all) reaches the name.
fn page_label(spec: &str) -> String {
    let Some(ranges) = pages(spec) else { return tr!("pages", "páginas").into() };
    ranges
        .iter()
        .map(|range| {
            if range.start() == range.end() { range.start().to_string() } else { format!("{}-{}", range.start(), range.end()) }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// What a step reports on, so the panel can show how far it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Meter {
    /// Nothing until it ends.
    Whole,
    /// `-progress pipe:1`: `out_time_us` against the length.
    Ffmpeg { total_us: u64 },
    /// Upscayl's "NN,NN%".
    Percent,
    /// `transcreve --espera` repeats its log's last line, where it writes
    /// "at 01:46:09 of 02:33:16".
    Transcreve,
    /// A count of frames (or pages) against the total.
    Frames { total: u64 },
}

/// One program run: `argv[0]` is the program's path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub argv: Vec<OsString>,
    pub meter: Meter,
}

/// The programs the actions run, by path. [`Tools::system`] finds them;
/// tests point them at fakes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub magick: PathBuf,
    pub avifenc: PathBuf,
    pub cp: PathBuf,
    pub sh: PathBuf,
    pub zip: PathBuf,
    pub gs: PathBuf,
    pub pdfinfo: PathBuf,
    pub pdftoppm: PathBuf,
    pub pdfimages: PathBuf,
    pub pdfunite: PathBuf,
    pub pdfseparate: PathBuf,
    pub pdftotext: PathBuf,
    pub jpegoptim: PathBuf,
    pub oxipng: PathBuf,
    pub exiftool: PathBuf,
    pub tesseract: PathBuf,
    /// What `tesseract` is asked to read in, as its `-l` takes it.
    pub ocr_languages: String,
    pub rembg: PathBuf,
    pub transcreve: PathBuf,
    pub upscayl: PathBuf,
    pub upscayl_models: PathBuf,
    /// Where "Upscale 2×" keeps a video's finished blocks, a folder each.
    pub blocks: PathBuf,
}

impl Tools {
    /// The programs on this machine. Reads `PATH` and the disk: call it on a worker.
    pub fn system() -> Self {
        let home = crate::places::home();
        let tesseract = which("tesseract");
        let upscayl = crate::places::data_dir().join("upscayl");
        // Where Upscayl's own packages put it.
        let packaged = Path::new("/opt/Upscayl/resources");
        Self {
            // The system's: Homebrew's ffmpeg has no OGG encoder.
            ffmpeg: first_of(["/usr/bin/ffmpeg".into(), which("ffmpeg")]),
            ffprobe: first_of(["/usr/bin/ffprobe".into(), which("ffprobe")]),
            magick: magick_path(),
            avifenc: which("avifenc"),
            cp: which("cp"),
            sh: "/bin/sh".into(),
            zip: which("zip"),
            gs: which("gs"),
            pdfinfo: which("pdfinfo"),
            pdftoppm: which("pdftoppm"),
            pdfimages: which("pdfimages"),
            pdfunite: which("pdfunite"),
            pdfseparate: which("pdfseparate"),
            pdftotext: which("pdftotext"),
            jpegoptim: which("jpegoptim"),
            oxipng: first_of([home.join(".cargo/bin/oxipng"), which("oxipng")]),
            exiftool: which("exiftool"),
            ocr_languages: ocr_languages(&tesseract),
            tesseract,
            rembg: first_of([home.join(".local/bin/rembg"), which("rembg")]),
            transcreve: transcreve(),
            upscayl_models: if upscayl.is_dir() { upscayl.join("models") } else { packaged.join("models") },
            upscayl: first_of([upscayl.join("upscayl-bin"), packaged.join("bin/upscayl-bin")]),
            blocks: crate::places::cache_dir().join("ampliar"),
        }
    }

    /// The name of the first program the steps need and this machine lacks.
    pub fn missing(steps: &[Step]) -> Option<String> {
        steps.iter().filter_map(|step| step.argv.first()).find(|program| !executable(Path::new(program))).map(|program| {
            Path::new(program).file_name().unwrap_or(program).to_string_lossy().into_owned()
        })
    }
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_absolute() && std::fs::metadata(path).is_ok_and(|md| md.is_file() && md.permissions().mode() & 0o111 != 0)
}

/// `name` along `PATH`, or `/usr/bin/name` when it is nowhere (then reported missing).
fn which(name: &str) -> PathBuf {
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join(name))
        .find(|path| executable(path))
        .unwrap_or_else(|| Path::new("/usr/bin").join(name))
}

/// The first of `paths` that runs, or the first (then reported missing).
fn first_of<const N: usize>(paths: [PathBuf; N]) -> PathBuf {
    paths.iter().find(|path| executable(path)).unwrap_or(&paths[0]).clone()
}

/// ImageMagick, which version 6 calls `convert`.
pub fn magick_path() -> PathBuf {
    first_of([which("magick"), which("convert")])
}

fn transcreve() -> PathBuf {
    first_of([crate::places::home().join(".local/bin/transcreve"), which("transcreve")])
}

/// Whether this machine has `transcreve`: it is on no package manager, so the
/// menu offers it only where it runs. The answer is read from the disk once,
/// by the startup worker, and kept.
pub fn transcribes() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| executable(&transcreve()))
}

fn ocr_languages(tesseract: &Path) -> String {
    let listed = std::process::Command::new(tesseract).arg("--list-langs").output();
    installed_languages(&String::from_utf8_lossy(&listed.map(|out| out.stdout).unwrap_or_default()))
}

/// The languages to read in, from `tesseract --list-langs`: all of them,
/// English last, since the others were added on purpose. A machine with the
/// whole set would take minutes a page: it keeps the interface's and English.
fn installed_languages(listed: &str) -> String {
    let installed = |language: &str| listed.lines().any(|line| line == language);
    let mut languages: Vec<&str> =
        listed.lines().filter(|line| !line.contains([' ', '/']) && !matches!(*line, "" | "osd" | "equ" | "eng")).collect();
    if languages.len() > 3 {
        languages.retain(|language| *language == "por" && crate::lang::pt());
    }
    if languages.is_empty() || installed("eng") {
        languages.push("eng");
    }
    languages.join("+")
}

fn os(parts: &[&dyn AsRef<OsStr>]) -> Vec<OsString> {
    parts.iter().map(|part| part.as_ref().to_os_string()).collect()
}

/// `path[0]`: ImageMagick reads only the first frame (or a layered file's composite).
fn first_frame(path: &Path) -> OsString {
    let mut spec = path.as_os_str().to_os_string();
    spec.push("[0]");
    spec
}

fn magick(tools: &Tools, args: Vec<OsString>) -> Step {
    let mut argv = os(&[&tools.magick, &"-limit", &"thread", &"4"]);
    argv.extend(args);
    Step { argv, meter: Meter::Whole }
}

/// ffmpeg reading `inputs` into `out`: quiet, its progress on stdout, at
/// most 8 threads. The length is left at 0 for the runner to probe.
fn ffmpeg(tools: &Tools, inputs: &[&Path], args: &[&str], out: &Path) -> Step {
    let mut argv = os(&[&tools.ffmpeg, &"-hide_banner", &"-nostdin", &"-loglevel", &"error", &"-nostats", &"-progress", &"pipe:1"]);
    for input in inputs {
        argv.extend(os(&[&"-i", input]));
    }
    argv.extend(args.iter().map(OsString::from));
    argv.extend(os(&[&"-threads", &"8", &out]));
    Step { argv, meter: Meter::Ffmpeg { total_us: 0 } }
}

/// Even sides, as H.264 in 4:2:0 needs.
const EVEN: &str = "scale=trunc(iw/2)*2:trunc(ih/2)*2";
/// H.264 and AAC that any player and editor opens.
const H264: [&str; 8] = ["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-movflags", "+faststart"];
/// The first real video (never a cover picture) and every sound.
const MAP_AV: [&str; 4] = ["-map", "0:V:0", "-map", "0:a?"];
/// The ad sizes, as `outputs` names them: 1:1, 4:5 and 9:16.
const AD_SIZES: [(u32, u32); 3] = [(1080, 1080), (1080, 1350), (1080, 1920)];

/// Writes no alpha: JPEG has none, so it lies on white.
fn flatten(out: &Path) -> Vec<OsString> {
    if matches!(lower_ext(out).as_str(), "jpg" | "jpeg" | "jpe" | "jfif") {
        os(&[&"-background", &"white", &"-alpha", &"remove", &"-alpha", &"off"])
    } else {
        Vec::new()
    }
}

/// Picture and video formats exiftool can write metadata into.
fn exiftool_writes(ext: &str) -> bool {
    matches!(
        ext,
        "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "tif" | "tiff" | "gif" | "webp" | "heic" | "heif" | "avif" | "jxl"
            | "psd" | "dng" | "cr2" | "cr3" | "crw" | "nef" | "nrw" | "arw" | "sr2" | "orf" | "rw2" | "pef" | "raf"
            | "srw" | "erf" | "mrw" | "3fr" | "iiq" | "mp4" | "m4v" | "mov" | "3gp" | "3g2"
    )
}

/// Why `action` cannot run on `input` at all, said before anything starts.
pub fn refuse(action: &Action, input: &Path) -> Option<String> {
    let ext = lower_ext(input);
    match action {
        Action::StripMetadata if FileClass::of(&ext) != Some(FileClass::Audio) && !exiftool_writes(&ext) => {
            Some(trf!("exiftool can't write metadata to {}", "O exiftool não grava metadados em {}", ext.to_uppercase()))
        }
        Action::PdfExtract(spec) if pages(spec).is_none() => Some(tr!("Invalid pages", "Páginas inválidas").into()),
        _ => None,
    }
}

/// A plain reason for a line a program (`argv`) wrote in English, when it is a known case.
pub fn explain(line: &str, argv: &[OsString]) -> Option<&'static str> {
    if line.contains("matches no streams") {
        // ffmpeg leaves the map's name out: the step's own map tells which.
        let sound = argv.iter().any(|arg| arg.as_encoded_bytes().starts_with(b"0:a") && !arg.as_encoded_bytes().ends_with(b"?"));
        Some(if sound { tr!("The file has no audio", "O arquivo não tem áudio") } else { tr!("The file has no video", "O arquivo não tem vídeo") })
    } else if line.contains("zip error: Nothing to do") {
        Some(tr!("The PDF has no images for the CBZ", "O PDF não tem imagens para o CBZ"))
    } else if line.contains("Illegal pageNo") {
        Some(tr!("The PDF does not have all those pages", "O PDF não tem todas essas páginas"))
    } else {
        None
    }
}

/// Folders the steps write into, made in the working folder before they run.
pub fn folders(action: &Action, out: &[PathBuf]) -> Vec<PathBuf> {
    let Some(first) = out.first() else { return Vec::new() };
    match action {
        Action::To(Format::PngPages) => vec![first.clone()],
        Action::To(Format::Cbz) => vec![first.with_file_name("pages")],
        _ => Vec::new(),
    }
}

/// Where "Copy text" leaves what it read, in the working folder.
pub const TEXT_FILE: &str = "text.txt";
/// The page "Copy text" is reading, drawn and read one at a time.
const OCR_PAGE: &str = "page";
/// Upscayl's model for pictures, and the tile that keeps the GPU calm
/// (the automatic one tripped a GPU fault, Xid 109).
const UPSCALE_MODEL: &str = "remacri-4x";
const UPSCALE_TILE: &str = "192";
/// The model "Remove background" uses, on the CPU.
const BACKGROUND_MODEL: &str = "isnet-general-use";

/// A picture for a program that reads only some formats, or ignores the
/// way a photo is turned: anything but `direct` goes through a PNG first,
/// upright. The picture the program reads, and the step that makes it.
fn readable(input: &Path, direct: &[&str], tools: &Tools) -> (PathBuf, Option<Step>) {
    if direct.contains(&lower_ext(input).as_str()) {
        return (input.to_path_buf(), None);
    }
    let png = PathBuf::from("entrada.png");
    (png.clone(), Some(magick(tools, os(&[&first_frame(input), &"-auto-orient", &png]))))
}

/// `readable`'s step, if any, then `then`.
fn after(first: Option<Step>, then: Step) -> Vec<Step> {
    first.into_iter().chain([then]).collect()
}

/// The programs that make `out` from `inputs` (one, or all of a merge).
/// Empty: the action is not available yet. Lengths (`Meter::Ffmpeg`) and
/// page counts (`Meter::Frames`) left at 0 are probed by the runner.
/// "Copy text" writes [`TEXT_FILE`]; a PDF with no text in it is then
/// read page by page ([`ocr_page`]). "Transcribe" is only its start: the
/// runner follows it ([`transcreve_wait`]) and writes `out` from its files.
pub fn steps(action: &Action, inputs: &[PathBuf], out: &[PathBuf], tools: &Tools) -> Vec<Step> {
    let Some(input) = inputs.first() else { return Vec::new() };
    let ext = lower_ext(input);
    let class = FileClass::of(&ext);
    let video = class == Some(FileClass::Video);
    if *action == Action::CopyText {
        return match class {
            Some(FileClass::Pdf) => {
                vec![Step { argv: os(&[&tools.pdftotext, &"-enc", &"UTF-8", &input, &TEXT_FILE]), meter: Meter::Whole }]
            }
            Some(FileClass::Image) => {
                let (picture, first) = readable(input, &["png"], tools);
                let base = TEXT_FILE.trim_end_matches(".txt");
                after(first, Step { argv: os(&[&tools.tesseract, &picture, &base, &"-l", &tools.ocr_languages]), meter: Meter::Whole })
            }
            _ => Vec::new(),
        };
    }
    let Some(first_out) = out.first() else { return Vec::new() };
    match action {
        Action::To(Format::Jpeg) => vec![magick(
            tools,
            os(&[
                &first_frame(input),
                &"-auto-orient",
                &"-background",
                &"white",
                &"-alpha",
                &"remove",
                &"-alpha",
                &"off",
                &"-quality",
                &"90",
                first_out,
            ]),
        )],
        Action::To(Format::Png) => vec![magick(tools, os(&[&first_frame(input), &"-auto-orient", first_out]))],
        Action::To(Format::Webp) => {
            // A GIF stays animated; anything else gives its first frame.
            let source = if ext == "gif" { input.as_os_str().to_os_string() } else { first_frame(input) };
            vec![magick(
                tools,
                os(&[&source, &"-auto-orient", &"-quality", &"85", &"-define", &"webp:method=6", first_out]),
            )]
        }
        Action::To(Format::Avif) => {
            // ImageMagick here writes no AVIF; avifenc reads only JPEG and PNG.
            let avif = |from: &Path| Step {
                argv: os(&[&tools.avifenc, &"-s", &"6", &"-j", &"4", &from, first_out]),
                meter: Meter::Whole,
            };
            if matches!(ext.as_str(), "jpg" | "jpeg" | "png") {
                vec![avif(input)]
            } else {
                let png = first_out.with_extension("avif-entrada.png");
                vec![magick(tools, os(&[&first_frame(input), &"-auto-orient", &png])), avif(&png)]
            }
        }
        Action::To(Format::Pdf) => {
            let mut args: Vec<OsString> = inputs.iter().map(|input| first_frame(input)).collect();
            args.extend(os(&[&"-auto-orient", first_out]));
            vec![magick(tools, args)]
        }
        Action::To(Format::Mp4) => {
            let args: Vec<&str> =
                MAP_AV.iter().chain(&["-vf", EVEN, "-crf", "23", "-preset", "medium", "-b:a", "192k"]).chain(&H264).copied().collect();
            vec![ffmpeg(tools, &[input], &args, first_out)]
        }
        Action::To(Format::Gif) => {
            // A palette of the whole video first, then the GIF drawn with it.
            let palette = first_out.with_extension("paleta.png");
            let scale = "fps=15,scale='min(480,iw)':-1:flags=lanczos";
            let make = format!("{scale},palettegen");
            let draw = format!("[0:v]{scale}[x];[x][1:v]paletteuse");
            vec![
                ffmpeg(tools, &[input], &["-vf", &make, "-frames:v", "1", "-update", "1"], &palette),
                ffmpeg(tools, &[input, &palette], &["-lavfi", &draw, "-loop", "0"], first_out),
            ]
        }
        Action::To(format @ (Format::Mp3 | Format::Flac | Format::Ogg)) => {
            let codec: &[&str] = match format {
                Format::Mp3 => &["-c:a", "libmp3lame", "-q:a", "2"],
                Format::Flac => &["-c:a", "flac"],
                _ => &["-c:a", "libvorbis", "-q:a", "6"],
            };
            let args: Vec<&str> = ["-map", "0:a:0", "-vn"].iter().chain(codec).copied().collect();
            vec![ffmpeg(tools, &[input], &args, first_out)]
        }
        Action::To(Format::PngPages) => {
            let mut prefix = first_out.as_os_str().to_os_string();
            prefix.push(tr!("/page", "/página"));
            let argv = os(&[&tools.pdftoppm, &"-progress", &"-png", &"-r", &"300", &input, &prefix]);
            vec![Step { argv, meter: Meter::Frames { total: 0 } }]
        }
        Action::To(Format::Cbz) => {
            // The pictures of the PDF, never redrawn: a JPEG stays the very
            // same, anything else (JBIG2, CCITT, JPEG 2000) becomes a PNG
            // any reader opens. Stored in page order, as some readers go by it.
            let pictures = first_out.with_file_name("pages");
            let mut prefix = pictures.as_os_str().to_os_string();
            prefix.push(tr!("/page", "/página"));
            let name = first_out.file_name().unwrap_or(OsStr::new("0.cbz"));
            let store = "cd -- \"$1\" && ls -1 | LC_ALL=C sort -V | \"$3\" -q -0 -@ \"../$2\"";
            vec![
                Step { argv: os(&[&tools.pdfimages, &"-j", &"-png", &input, &prefix]), meter: Meter::Whole },
                Step { argv: os(&[&tools.sh, &"-c", &store, &"sh", &pictures, &name, &tools.zip]), meter: Meter::Whole },
            ]
        }
        Action::Compress1920 => {
            let mut args = os(&[&first_frame(input), &"-auto-orient", &"-resize", &"1920x1920>"]);
            args.extend(flatten(first_out));
            args.extend(os(&[&"-quality", &"85", first_out]));
            vec![magick(tools, args)]
        }
        Action::OptimizeLossless => match ext.as_str() {
            // jpegoptim skips a link: it works on a copy, in place.
            "jpg" | "jpeg" | "jpe" | "jfif" => vec![
                Step { argv: os(&[&tools.cp, &input, first_out]), meter: Meter::Whole },
                Step { argv: os(&[&tools.jpegoptim, &"-q", first_out]), meter: Meter::Whole },
            ],
            "png" => vec![Step {
                argv: os(&[&tools.oxipng, &"-q", &"-o", &"4", &"--out", first_out, &input]),
                meter: Meter::Whole,
            }],
            _ => Vec::new(),
        },
        Action::WebpLossless => {
            vec![magick(tools, os(&[&first_frame(input), &"-auto-orient", &"-define", &"webp:lossless=true", first_out]))]
        }
        Action::Thumb256 => vec![magick(
            tools,
            os(&[
                &first_frame(input),
                &"-auto-orient",
                &"-thumbnail",
                &"256x256^",
                &"-gravity",
                &"center",
                &"-extent",
                &"256x256",
                first_out,
            ]),
        )],
        Action::AdFormats if video => AD_SIZES
            .iter()
            .zip(out)
            .map(|((width, height), out)| {
                let fit = format!(
                    "scale={width}:{height}:force_original_aspect_ratio=increase,crop={width}:{height},setsar=1"
                );
                let args: Vec<&str> =
                    MAP_AV.iter().chain(&["-vf", &fit, "-crf", "20", "-preset", "medium", "-b:a", "192k"]).chain(&H264).copied().collect();
                ffmpeg(tools, &[input], &args, out)
            })
            .collect(),
        Action::AdFormats => AD_SIZES
            .iter()
            .zip(out)
            .map(|((width, height), out)| {
                let size = format!("{width}x{height}");
                let mut args = os(&[
                    &first_frame(input),
                    &"-auto-orient",
                    &"-resize",
                    &format!("{size}^"),
                    &"-gravity",
                    &"center",
                    &"-extent",
                    &size,
                ]);
                args.extend(flatten(out));
                args.extend(os(&[&"-quality", &"90", out]));
                magick(tools, args)
            })
            .collect(),
        Action::WhiteBorder => {
            let mut args = os(&[&first_frame(input), &"-auto-orient", &"-bordercolor", &"white", &"-border", &"20x20"]);
            args.extend(flatten(first_out));
            args.extend(os(&[&"-quality", &"92", first_out]));
            vec![magick(tools, args)]
        }
        Action::StripMetadata if class == Some(FileClass::Audio) => {
            let args = ["-map", "0:a", "-map_metadata", "-1", "-map_chapters", "-1", "-fflags", "+bitexact", "-c", "copy"];
            vec![ffmpeg(tools, &[input], &args, first_out)]
        }
        Action::StripMetadata => {
            // Everything goes but how to turn the picture and its colors.
            let argv = os(&[
                &tools.exiftool,
                &"-q",
                &"-q",
                &"-all=",
                &"--icc_profile:all",
                &"-tagsfromfile",
                &"@",
                &"-Orientation",
                &"-o",
                first_out,
                &input,
            ]);
            vec![Step { argv, meter: Meter::Whole }]
        }
        Action::VideoCompress => {
            let args: Vec<&str> = MAP_AV
                .iter()
                .chain(&["-vf", EVEN, "-crf", "28", "-preset", "fast", "-b:a", "128k"])
                .chain(&H264)
                .copied()
                .collect();
            vec![ffmpeg(tools, &[input], &args, first_out)]
        }
        Action::VideoProxy => {
            // 720 lines at most, a keyframe every 12 frames: light to scrub and cut.
            let fit = "scale=-2:'min(720,trunc(ih/2)*2)'";
            let args: Vec<&str> = MAP_AV
                .iter()
                .chain(&["-vf", fit, "-crf", "23", "-preset", "veryfast", "-tune", "fastdecode", "-g", "12", "-bf", "0", "-b:a", "192k"])
                .chain(&H264)
                .copied()
                .collect();
            vec![ffmpeg(tools, &[input], &args, first_out)]
        }
        Action::Normalize => {
            let args = ["-map", "0:a:0", "-vn", "-af", "loudnorm=I=-16:TP=-1.5:LRA=11", "-ar", "48000", "-c:a", "flac"];
            vec![ffmpeg(tools, &[input], &args, first_out)]
        }
        Action::PdfCompress => {
            let mut target = OsString::from("-sOutputFile=");
            target.push(first_out);
            let argv = os(&[
                &tools.gs,
                &"-dSAFER",
                &"-dBATCH",
                &"-dNOPAUSE",
                &"-sDEVICE=pdfwrite",
                &"-dCompatibilityLevel=1.4",
                &"-dPDFSETTINGS=/ebook",
                &target,
                &input,
            ]);
            vec![Step { argv, meter: Meter::Frames { total: 0 } }]
        }
        Action::PdfMerge => {
            let mut argv = os(&[&tools.pdfunite]);
            argv.extend(inputs.iter().map(|input| input.as_os_str().to_os_string()));
            argv.push(first_out.as_os_str().to_os_string());
            vec![Step { argv, meter: Meter::Whole }]
        }
        Action::PdfExtract(spec) => {
            let Some(ranges) = pages(spec) else { return Vec::new() };
            let piece = |page: u32| first_out.with_file_name(format!("page-{page}.pdf"));
            let mut split: Vec<Step> = ranges
                .iter()
                .map(|range| Step {
                    argv: os(&[
                        &tools.pdfseparate,
                        &"-f",
                        &range.start().to_string(),
                        &"-l",
                        &range.end().to_string(),
                        &input,
                        &first_out.with_file_name("page-%d.pdf"),
                    ]),
                    meter: Meter::Whole,
                })
                .collect();
            let mut join = os(&[&tools.pdfunite]);
            join.extend(ranges.iter().flat_map(|range| range.clone()).map(|page| piece(page).into_os_string()));
            join.push(first_out.as_os_str().to_os_string());
            split.push(Step { argv: join, meter: Meter::Whole });
            split
        }
        Action::Upscale(factor @ (2 | 4)) if class == Some(FileClass::Image) => {
            // upscayl-bin reads JPEG, PNG and WebP, and never turns a photo upright.
            let (picture, first) = readable(input, &["png"], tools);
            let argv = os(&[
                &tools.upscayl,
                &"-i",
                &picture,
                &"-o",
                first_out,
                &"-s",
                &factor.to_string(),
                &"-m",
                &tools.upscayl_models,
                &"-n",
                &UPSCALE_MODEL,
                &"-t",
                &UPSCALE_TILE,
                &"-f",
                &"png",
            ]);
            after(first, Step { argv, meter: Meter::Percent })
        }
        // In blocks, which the runner makes: these only name the programs.
        _ if upscales_video(action, input) => video::upscale_video_steps(input, first_out, tools),
        Action::RemoveBackground if class == Some(FileClass::Image) => {
            // rembg reads these and turns a photo upright itself.
            let (picture, first) = readable(input, &["jpg", "jpeg", "png", "webp"], tools);
            let argv = os(&[&tools.rembg, &"i", &"-m", &BACKGROUND_MODEL, &picture, first_out]);
            after(first, Step { argv, meter: Meter::Whole })
        }
        // The file's own path: transcreve names its files after it.
        Action::Transcribe => vec![Step { argv: os(&[&tools.transcreve, &input]), meter: Meter::Whole }],
        _ => Vec::new(),
    }
}

/// The model an action on `input` needs beside its programs, missing on
/// this machine: Remacri for a picture, the light one for a video.
pub fn missing_model(action: &Action, input: &Path, tools: &Tools) -> Option<String> {
    let Action::Upscale(_) = action else { return None };
    let model = if upscales_video(action, input) { VIDEO_MODEL } else { UPSCALE_MODEL };
    let file = |ext: &str| tools.upscayl_models.join(format!("{model}.{ext}"));
    (!file("param").is_file() || !file("bin").is_file()).then(|| trf!("The {model} model is missing", "Falta o modelo {model}"))
}

/// Draws page `page` of a PDF with no text in it and reads it: the text
/// lands in `page.txt`, beside the picture `page.png`.
pub fn ocr_page(input: &Path, page: u64, tools: &Tools) -> Vec<Step> {
    let page = page.to_string();
    let picture = format!("{OCR_PAGE}.png");
    vec![
        Step {
            argv: os(&[
                &tools.pdftoppm,
                &"-f",
                &page,
                &"-l",
                &page,
                &"-r",
                &"300",
                &"-gray",
                &"-png",
                &"-singlefile",
                &input,
                &OCR_PAGE,
            ]),
            meter: Meter::Whole,
        },
        Step { argv: os(&[&tools.tesseract, &picture, &OCR_PAGE, &"-l", &tools.ocr_languages]), meter: Meter::Whole },
    ]
}

/// Where [`ocr_page`] leaves a page's text and picture, in the working folder.
pub fn ocr_page_files() -> [PathBuf; 2] {
    [PathBuf::from(format!("{OCR_PAGE}.txt")), PathBuf::from(format!("{OCR_PAGE}.png"))]
}

/// Waits a while on the transcription `stem`: exits 0 once it is done
/// (and lists its files), 75 while it runs (saying its log's last line),
/// anything else when it failed.
pub fn transcreve_wait(stem: &str, tools: &Tools) -> Step {
    Step { argv: os(&[&tools.transcreve, &"--espera", &stem, &"--max", &"15"]), meter: Meter::Transcreve }
}

/// `transcreve --espera`'s answer while the transcription runs.
pub const TRANSCREVE_RUNNING: i32 = 75;

/// The transcription's name, from the line `transcreve` starts its report
/// with: done ("pronto: x (…"), started ("disparado: x (…") or already
/// running ("já em andamento: x (…").
pub fn transcreve_stem(line: &str) -> Option<&str> {
    let rest = ["pronto: ", "disparado: ", "já em andamento: "].iter().find_map(|head| line.strip_prefix(head))?;
    rest.split_whitespace().next().filter(|stem| !stem.is_empty())
}

/// The running text of a finished transcription, from its report
/// ("texto:      /…/x-texto.txt"), and the segments beside it.
pub fn transcreve_files(line: &str) -> Option<(PathBuf, PathBuf)> {
    let path = line.strip_prefix("texto:")?.trim();
    let base = path.strip_suffix("-texto.txt").filter(|_| path.starts_with('/'))?;
    Some((PathBuf::from(path), PathBuf::from(format!("{base}-segments.tsv"))))
}

/// Why a transcription failed, from what `transcreve` said: its log's
/// "FALHOU: why", or else the last thing it wrote.
pub fn transcreve_failure(said: &[String]) -> String {
    let lines = || said.iter().map(|line| line.trim()).filter(|line| !line.is_empty());
    // "FALHOU: stem" heads the report (a stem has no spaces); the log's own
    // "12:00:00 FALHOU: why" lines tell why.
    let reason = lines().filter_map(|line| line.split_once("FALHOU: ").map(|(_, why)| why.trim())).rfind(|why| why.contains(' '));
    reason.or_else(|| lines().next_back()).map(|why| why.trim_start_matches("erro: ").to_string()).unwrap_or_else(|| tr!("failed", "falhou").into())
}

/// Text as read, ready to paste: pages (form feeds) become line breaks,
/// line ends lose their spaces, at most one blank line in a row.
pub fn clean_text(raw: &str) -> String {
    let mut out = String::new();
    let mut blank = 0;
    for line in raw.replace('\u{c}', "\n").lines().map(str::trim_end) {
        if line.trim().is_empty() {
            blank += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        out.push_str(line);
        blank = 0;
    }
    out
}

/// A PDF's text as pdftotext writes it (a form feed ends each page), page
/// by page, and the pages (1-based) to read from their pixels instead: those
/// with no text, when they are at least half the PDF (a scan, maybe with a
/// typed cover). A few blank pages amid text are left alone: a full-page
/// photo would only read as noise.
pub fn pdf_text_pages(raw: &str) -> (Vec<String>, Vec<u64>) {
    let mut pages: Vec<String> = raw.split('\u{c}').map(clean_text).collect();
    if pages.len() > 1 && pages.last().is_some_and(String::is_empty) {
        pages.pop();
    }
    let blank: Vec<u64> = (1..).zip(&pages).filter(|(_, text)| text.is_empty()).map(|(page, _)| page).collect();
    let scan = blank.len() * 2 >= pages.len();
    (pages, if scan { blank } else { Vec::new() })
}

/// SubRip subtitles from transcreve's segments ("start<TAB>end<TAB>text",
/// in seconds). Rows that do not parse or say nothing are left out.
pub fn srt(segments: &str) -> String {
    let clock = |seconds: f64| {
        let ms = (seconds.max(0.0) * 1000.0).round() as u64;
        format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
    };
    let mut out = String::new();
    let mut n = 0;
    for row in segments.lines() {
        let mut fields = row.splitn(3, '\t');
        let (Some(start), Some(end), Some(text)) = (fields.next(), fields.next(), fields.next()) else { continue };
        let (Ok(start), Ok(end)) = (start.trim().parse::<f64>(), end.trim().parse::<f64>()) else { continue };
        if !start.is_finite() || !end.is_finite() {
            continue;
        }
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        n += 1;
        out.push_str(&format!("{n}\n{} --> {}\n{text}\n\n", clock(start), clock(end.max(start))));
    }
    out
}

/// Pages (or frames) done, from a line of gs ("Page 3"), pdftoppm
/// `-progress` ("3 12 page-03.png") or ffmpeg ("frame=3").
pub fn count_done(line: &str) -> Option<u64> {
    let line = line.trim();
    if let Some(frames) = line.strip_prefix("frame=") {
        return frames.trim().parse().ok();
    }
    if let Some(page) = line.strip_prefix("Page ") {
        // gs says it starts a page: the one before is done.
        return page.trim().parse::<u64>().ok().map(|page| page.saturating_sub(1));
    }
    let mut words = line.split_whitespace();
    let (done, total) = (words.next()?.parse::<u64>().ok()?, words.next()?.parse::<u64>().ok()?);
    (done <= total && words.next().is_some()).then_some(done)
}

/// Microseconds written so far, from ffmpeg's `-progress` lines.
pub fn ffmpeg_out_time(line: &str) -> Option<u64> {
    let line = line.trim();
    if let Some(value) = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms=")) {
        return value.trim().parse().ok();
    }
    let clock = line.strip_prefix("out_time=")?;
    let (hms, fraction) = clock.trim().split_once('.').unwrap_or((clock.trim(), "0"));
    let seconds = clock_seconds(hms.trim_start_matches('-'))?;
    let digits: String = fraction.chars().take(6).collect();
    let micros: u64 = format!("{digits:0<6}").parse().ok()?;
    Some(seconds * 1_000_000 + micros)
}

/// The percentage in a line like "12,34%" (or "12.34%"), 0 to 100.
pub fn percent(line: &str) -> Option<f32> {
    let end = line.rfind('%')?;
    let head = &line[..end];
    let start = head
        .rfind(|c: char| !(c.is_ascii_digit() || c == ',' || c == '.'))
        .map_or(0, |i| i + head[i..].chars().next().map_or(0, char::len_utf8));
    let value: f32 = head[start..].replace(',', ".").parse().ok()?;
    (0.0..=100.0).contains(&value).then_some(value)
}

/// `transcreve`'s "at 01:46:09 of 02:33:16": seconds done and in all. Only
/// "at" as a word of its own counts ("format", "that" never do).
pub fn transcreve_at(line: &str) -> Option<(u64, u64)> {
    line.match_indices("at ")
        .filter(|(index, _)| line[..*index].chars().next_back().is_none_or(|c| !c.is_alphanumeric()))
        .find_map(|(index, found)| {
            let (at, rest) = line[index + found.len()..].split_once(" of ")?;
            let total = rest.split_whitespace().next()?;
            Some((clock_seconds(at.trim())?, clock_seconds(total)?))
        })
}

/// "01:46:09", "46:09" or "9" in seconds.
fn clock_seconds(text: &str) -> Option<u64> {
    if text.is_empty() {
        return None;
    }
    text.split(':').try_fold(0u64, |total, part| Some(total * 60 + part.parse::<u64>().ok()?))
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_media;
#[cfg(test)]
mod tests_tools;
#[cfg(test)]
mod tests_video;
