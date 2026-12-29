//! A preview decoded in a confined process: both sides of what crosses over.
//! The app asks in one argument; the answer is a JSON with everything said
//! about the file, then the raw pixels of its pictures.

use qk_media::sandbox::{self, Outcome};
use qk_ui::preview_cache::MdBlock;
use serde::{Deserialize, Serialize};

use super::*;

pub const WORKER_JOB: &str = "preview";
/// Room for each program a preview may run, one after the other.
const WORKER_TIMEOUT: Duration = Duration::from_secs(60);
/// A picture at its largest, the reduced copy and a text at its limit fit well.
const ANSWER_LIMIT: usize = 160 << 20;

#[derive(Serialize, Deserialize)]
struct Request {
    pt: bool,
    /// [`SCREEN_PPP`].
    ppp: u32,
    page: u32,
    known: Option<Known>,
}

/// What a document already told: turning a page doesn't ask for it again.
#[derive(Serialize, Deserialize)]
enum Known {
    Pdf { pages: u32, paper: Option<String> },
    /// How many pages, and the name of the one asked for.
    Comic { pages: usize, name: String },
}

#[derive(Serialize, Deserialize)]
struct Decoded {
    body: PreviewBody,
    color: Option<String>,
    about: Option<(String, Vec<(String, String)>)>,
    details: Vec<(String, Vec<(String, String)>)>,
    histogram: Option<Vec<f32>>,
    /// Sizes of the pictures that follow: the body's in order, then the
    /// reduced copy when there is one.
    pictures: Vec<[usize; 2]>,
    reduced: bool,
    pdf: Option<(u32, Option<String>)>,
    /// The names of a comic's pages, read this time.
    comic: Option<Arc<Vec<String>>>,
}

/// [`super::decode`] in a confined process.
pub fn decode(path: &Path, page: u32, facts: &mut FileFacts, openers: &mut Openers) -> (PreviewBody, Option<Arc<ColorImage>>) {
    let request = Request {
        pt: qk_core::lang::pt(),
        ppp: SCREEN_PPP.load(Ordering::Relaxed),
        page,
        known: openers.known(path, page),
    };
    let request = serde_json::to_string(&request).unwrap_or_default();
    let answer = sandbox::run(&[WORKER_JOB.into(), request.into()], &[path], WORKER_TIMEOUT, ANSWER_LIMIT, None);
    let read = match &answer {
        Outcome::Done(answer) => read(answer),
        Outcome::Crashed(_) | Outcome::Stopped(_) => None,
    };
    let Some((mut decoded, small)) = read else {
        return (PreviewBody::Nothing(tr!("Could not open this file", "Não foi possível abrir este arquivo").to_string()), None);
    };
    if let Some((pages, paper)) = decoded.pdf.take() {
        openers.remember_pdf(path, pages, paper);
    }
    if let (Some(names), Some(key)) = (decoded.comic.take(), comic_key(path)) {
        openers.remember_comic(key, names);
    }
    facts.color = decoded.color;
    facts.about = decoded.about;
    facts.details = decoded.details;
    facts.histogram = decoded.histogram.and_then(|steps| <[f32; 64]>::try_from(steps).ok()).map(Arc::new);
    (decoded.body, small)
}

/// The answer with its pictures back in place; `None` when it does not add up.
fn read(answer: &[u8]) -> Option<(Decoded, Option<Arc<ColorImage>>)> {
    let (len, rest) = answer.split_at_checked(8)?;
    let len = usize::try_from(u64::from_le_bytes(len.try_into().ok()?)).ok()?;
    let (json, mut pixels) = rest.split_at_checked(len)?;
    let mut decoded: Decoded = serde_json::from_slice(json).ok()?;
    if !honest(&decoded) {
        return None;
    }
    let mut pictures = Vec::with_capacity(decoded.pictures.len());
    for size in &decoded.pictures {
        let [w, h] = *size;
        if w == 0 || h == 0 || w.max(h) > MAX_SIDE_SCALED as usize {
            return None;
        }
        let (bytes, rest) = pixels.split_at_checked(w * h * 4)?;
        pixels = rest;
        let mut image = ColorImage::filled(*size, egui::Color32::TRANSPARENT);
        image.as_raw_mut().copy_from_slice(bytes);
        pictures.push(Arc::new(image));
    }
    let small = if decoded.reduced { Some(pictures.pop()?) } else { None };
    let shown = pictures.len();
    let mut pictures = pictures.into_iter();
    let whole = match &mut decoded.body {
        PreviewBody::Image { image, .. } => {
            *image = pictures.next();
            shown == 1
        }
        PreviewBody::Pdf { image, page, pages, .. } => {
            *image = pictures.next();
            shown == 1 && *page < *pages
        }
        PreviewBody::Animated { frames, delays, .. } => {
            *frames = Some(Arc::new(pictures.zip(delays.iter().copied()).collect()));
            shown > 0 && shown == delays.len()
        }
        PreviewBody::Audio(facts) => {
            facts.cover = pictures.next();
            shown <= 1
        }
        _ => shown == 0,
    };
    whole.then_some((decoded, small))
}

/// Whether a decoder keeping to its own limits could have said this much. The
/// window lays out all it is told, and a broken one could tell it millions of rows.
fn honest(decoded: &Decoded) -> bool {
    // A broken letter takes three bytes as text, and every block, run or cell
    // takes at least one letter of its file.
    const LETTERS: usize = 3 * TEXT_LIMIT;
    const ROWS: usize = 2000;
    let rows: usize = decoded.about.iter().chain(&decoded.details).map(|(_, rows)| 1 + rows.len()).sum();
    // What was deduced from the names comes on top of what was listed.
    let listed = |entries: usize| entries <= 2 * archive::MAX_ENTRIES;
    rows <= ROWS
        && match &decoded.body {
            PreviewBody::Animated { delays, .. } => delays.len() <= MAX_GIF_FRAMES,
            PreviewBody::Audio(facts) => facts.peaks.len() <= WAVE_BARS,
            PreviewBody::Archive(tree) => listed(tree.entries.len()),
            PreviewBody::Torrent(torrent) => {
                listed(torrent.files.len()) && torrent.trackers.len() <= torrent::MAX_TRACKERS
            }
            PreviewBody::Text { body, .. } => body.len() <= LETTERS,
            PreviewBody::Markdown(doc) => doc.blocks.iter().map(pieces).sum::<usize>() <= LETTERS,
            _ => true,
        }
}

/// What the window lays out one by one in a block.
fn pieces(block: &MdBlock) -> usize {
    1 + match block {
        MdBlock::Heading { spans, .. } | MdBlock::Item { spans, .. } | MdBlock::Paragraph(spans) | MdBlock::Quote(spans) => {
            spans.len()
        }
        MdBlock::Table { rows, .. } => rows.iter().map(|row| 1 + row.len()).sum(),
        MdBlock::Code { .. } | MdBlock::Rule => 0,
    }
}

/// Worker side of [`decode`].
pub fn answer(out: sandbox::Answer, path: &Path, request: &str) -> ! {
    let Ok(request) = serde_json::from_str::<Request>(request) else { out.send(&[]) };
    speak(request.pt);
    SCREEN_PPP.store(request.ppp, Ordering::Relaxed);
    let mut openers = Openers::default();
    let seeded = request.known.is_some();
    match request.known {
        Some(Known::Pdf { pages, paper }) => openers.remember_pdf(path, pages, paper),
        Some(Known::Comic { pages, name }) => {
            let mut names = vec![String::new(); pages];
            if let (Some(slot), Some(key)) = (names.get_mut(request.page as usize), comic_key(path)) {
                *slot = name;
                openers.remember_comic(key, Arc::new(names));
            }
        }
        None => {}
    }
    let bytes = std::fs::metadata(path).ok().map(|md| md.len());
    let mut facts = FileFacts { bytes, ..FileFacts::default() };
    let (mut body, small) = super::decode(path, request.page, &mut facts, &mut openers);
    // JSON has no NaN, which a broken song may well hold.
    let finite = |step: &mut f32| *step = if step.is_finite() { *step } else { 0.0 };
    if let PreviewBody::Audio(facts) = &mut body {
        facts.peaks.iter_mut().for_each(finite);
    }
    let mut histogram = facts.histogram.map(|steps| steps.to_vec());
    histogram.iter_mut().flatten().for_each(finite);

    let mut pictures: Vec<Arc<ColorImage>> = match &body {
        PreviewBody::Image { image, .. } | PreviewBody::Pdf { image, .. } => image.iter().cloned().collect(),
        PreviewBody::Animated { frames, .. } => frames.iter().flat_map(|frames| frames.iter().map(|(image, _)| image.clone())).collect(),
        PreviewBody::Audio(facts) => facts.cover.iter().cloned().collect(),
        _ => Vec::new(),
    };
    let reduced = small.is_some();
    pictures.extend(small);
    let decoded = Decoded {
        body,
        color: facts.color,
        about: facts.about,
        details: facts.details,
        histogram,
        pictures: pictures.iter().map(|image| image.size).collect(),
        reduced,
        pdf: openers.pdf.remove(path).filter(|_| !seeded).map(|info| (info.pages, info.paper)),
        comic: openers.comics.into_values().next().filter(|_| !seeded),
    };
    let json = serde_json::to_vec(&decoded).unwrap_or_default();
    let len = (json.len() as u64).to_le_bytes();
    let mut parts: Vec<&[u8]> = vec![&len, &json];
    parts.extend(pictures.iter().map(|image| image.as_raw()));
    out.send(&parts)
}

pub const PDF_TEXT_JOB: &str = "pdf-text";

/// [`extract_pdf_text_inner`] in a confined process.
pub fn pdf_text(path: &Path, cancel: &std::sync::atomic::AtomicBool) -> Result<Arc<str>, String> {
    let pt = if qk_core::lang::pt() { "pt" } else { "en" };
    match sandbox::run(&[PDF_TEXT_JOB.into(), pt.into()], &[path], WORKER_TIMEOUT, 6 * PDF_TEXT_LIMIT, Some(cancel)) {
        Outcome::Done(answer) => serde_json::from_slice(&answer).unwrap_or_else(|err| Err(err.to_string())),
        _ if cancel.load(Ordering::Relaxed) => Err(tr!("Text reading canceled", "Leitura de texto cancelada").to_string()),
        _ => Err(tr!("Could not extract text from this PDF", "Não foi possível extrair texto deste PDF").to_string()),
    }
}

/// Worker side of [`pdf_text`].
pub fn answer_pdf_text(out: sandbox::Answer, path: &Path, pt: bool) -> ! {
    speak(pt);
    out.send(&[&serde_json::to_vec(&extract_pdf_text_inner(path, None)).unwrap_or_default()])
}

/// The app's language, for the messages an answer brings.
fn speak(pt: bool) {
    use qk_core::lang::{use_language, Language};
    use_language(if pt { Language::Portuguese } else { Language::English });
}

impl Openers {
    fn known(&self, path: &Path, page: u32) -> Option<Known> {
        if let Some(info) = self.pdf.get(path).filter(|info| info.identity.is_some() && info.identity == PdfIdentity::read(path)) {
            return Some(Known::Pdf { pages: info.pages, paper: info.paper.clone() });
        }
        let names = self.comics.get(&comic_key(path)?)?;
        Some(Known::Comic { pages: names.len(), name: names.get(page as usize)?.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qk_ui::preview_cache::{ArchiveEntry, ArchiveTree, MarkdownDoc};

    #[test]
    fn an_answer_that_does_not_add_up_shows_nothing() {
        let answer = |body: PreviewBody, pictures: Vec<[usize; 2]>, pixels: usize| {
            let decoded = Decoded {
                body,
                color: None,
                about: None,
                details: Vec::new(),
                histogram: None,
                pictures,
                reduced: false,
                pdf: None,
                comic: None,
            };
            let json = serde_json::to_vec(&decoded).unwrap();
            [&(json.len() as u64).to_le_bytes()[..], &json, &vec![7; pixels]].concat()
        };
        let picture = || PreviewBody::Image { image: None, source: [2, 1] };
        let page = |page, pages| PreviewBody::Pdf { image: None, page, pages, paper: None };
        let shown = |answer: &[u8]| read(answer).map(|(decoded, _)| decoded.body);

        let whole = answer(picture(), vec![[2, 1]], 8);
        assert!(matches!(shown(&whole), Some(PreviewBody::Image { image: Some(image), .. }) if image.as_raw() == [7; 8]));
        assert!(shown(&whole[..whole.len() - 1]).is_none(), "pixels missing");
        assert!(shown(&answer(picture(), vec![], 0)).is_none(), "a picture without pixels");
        assert!(shown(&answer(picture(), vec![[usize::MAX, 4]], 8)).is_none(), "a size that overflows");
        assert!(shown(&answer(page(0, 1), vec![[2, 1]], 8)).is_some());
        assert!(shown(&answer(page(1, 1), vec![[2, 1]], 8)).is_none(), "a page past the end");
        let animated = PreviewBody::Animated { frames: None, delays: vec![Duration::ZERO; 2], source: [2, 1] };
        assert!(shown(&answer(animated, vec![[2, 1]], 8)).is_none(), "fewer frames than delays");
        assert!(shown(&[0; 4]).is_none() && shown(&[]).is_none());

        // No more than a decoder keeping to its limits can say.
        let frames = |many| PreviewBody::Animated { frames: None, delays: vec![Duration::ZERO; many], source: [1, 1] };
        let gif = |many| shown(&answer(frames(many), vec![[1, 1]; many], 4 * many));
        assert!(gif(MAX_GIF_FRAMES).is_some() && gif(MAX_GIF_FRAMES + 1).is_none());
        let table = |cells| {
            let blocks = vec![MdBlock::Table { rows: vec![vec![String::new(); cells]], header: false }];
            shown(&answer(PreviewBody::Markdown(Arc::new(MarkdownDoc { blocks, source: "".into(), lines: 0 })), vec![], 0))
        };
        assert!(table(3 * TEXT_LIMIT - 2).is_some() && table(3 * TEXT_LIMIT - 1).is_none());
        let archive = |many| {
            let entries = vec![ArchiveEntry { path: "a".into(), size: 0, dir: false }; many];
            let tree = ArchiveTree { entries, truncated: true, ..Default::default() };
            shown(&answer(PreviewBody::Archive(Arc::new(tree)), vec![], 0))
        };
        assert!(archive(2 * archive::MAX_ENTRIES).is_some() && archive(2 * archive::MAX_ENTRIES + 1).is_none());
    }
}
