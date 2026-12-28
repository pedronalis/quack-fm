//! Office files read by the Quack itself, no office suite needed: Word,
//! Writer and slides by their XML (`office_text`), spreadsheets as tables
//! (`sheet`), RTF by its control words, and the old binary formats by the
//! text they hold.

use std::path::Path;

use qk_ui::{MarkdownDoc, MdBlock, MdSpan};

use super::{office_text, sheet};

pub const EXTENSIONS: [&str; 12] = ["docx", "doc", "odt", "rtf", "xlsx", "xls", "ods", "pptx", "ppt", "odp", "docm", "xlsm"];

/// A file read whole above this is refused (a legacy binary or an RTF).
const MAX_FILE: u64 = 64 * 1024 * 1024;

/// XML nested deeper than this is refused before it is parsed: the parser
/// recurses once per level, and a hostile file would overflow the worker's
/// stack and take the whole program down. Real documents stay under 40.
const MAX_XML_DEPTH: usize = 256;

/// Rows of one table a preview keeps.
const MAX_TABLE_ROWS: usize = 2000;
/// Columns of one table a preview keeps (prevents OOM/hang on wide tables).
const MAX_TABLE_COLS: usize = 60;

pub fn is_office(ext: &str) -> bool {
    EXTENSIONS.contains(&ext)
}

/// Maximum blocks retained from legacy binary or RTF documents.
const MAX_BLOCKS: usize = 5000;

pub fn read(path: &Path) -> Result<MarkdownDoc, String> {
    let ext = super::extension(path);
    match ext.as_str() {
        "docx" | "docm" | "odt" | "pptx" | "odp" => office_text::read(path),
        "xlsx" | "xlsm" | "ods" => sheet::read(path),
        "rtf" => Ok(doc(rtf(&small_file(path)?), MAX_BLOCKS)),
        // A sheet's cells are single words, which the text runs below skip.
        "xls" => {
            let bytes = small_file(path)?;
            let cells = xls_strings(&bytes);
            Ok(doc(if cells.is_empty() { legacy_text(&bytes) } else { paragraphs(cells) }, MAX_BLOCKS))
        }
        _ => Ok(doc(legacy_text(&small_file(path)?), MAX_BLOCKS)),
    }
    .and_then(|doc| if doc.blocks.is_empty() { Err(tr!("The document has no text", "O documento não tem texto").into()) } else { Ok(doc) })
}

fn small_file(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(tr!("The file is too large to preview", "Arquivo grande demais para a prévia").into());
    }
    Ok(bytes)
}

/// `blocks`, at most `max`, with their text as the "source" view.
pub fn doc(mut blocks: Vec<MdBlock>, max: usize) -> MarkdownDoc {
    blocks.truncate(max);
    let source = blocks.iter().filter_map(plain).collect::<Vec<_>>().join("\n");
    let lines = source.lines().count();
    MarkdownDoc { blocks, source: source.into(), lines }
}

/// A block's text, for the "source" view.
pub fn plain(block: &MdBlock) -> Option<String> {
    let spans = match block {
        MdBlock::Heading { spans, .. } | MdBlock::Paragraph(spans) | MdBlock::Quote(spans) => spans,
        MdBlock::Item { spans, .. } => spans,
        MdBlock::Code { text, .. } => return Some(text.clone()),
        MdBlock::Table { rows, .. } => {
            return Some(rows.iter().map(|row| row.join("\t").replace('\n', " ")).collect::<Vec<_>>().join("\n"));
        }
        MdBlock::Rule => return None,
    };
    Some(spans.iter().map(|s| s.text.as_str()).collect())
}

/// An office part's XML, refused when nested too deep to parse safely.
pub fn parse_xml(xml: &str) -> Result<roxmltree::Document<'_>, String> {
    if qk_media::epub::xml_depth(xml) > MAX_XML_DEPTH {
        return Err(tr!("The document is nested too deeply to preview", "Documento aninhado demais para a prévia").into());
    }
    roxmltree::Document::parse(xml).map_err(|e| trf!("Unreadable XML: {e}", "XML ilegível: {e}"))
}

/// A table without its empty rows and trailing empty columns, at most
/// `MAX_TABLE_ROWS` long and `MAX_TABLE_COLS` wide; nothing when no cell has text.
pub fn table_block(rows: Vec<Vec<String>>, header: bool) -> Option<MdBlock> {
    let mut rows: Vec<Vec<String>> = rows
        .into_iter()
        .filter(|row| row.iter().any(|cell| !cell.trim().is_empty()))
        .take(MAX_TABLE_ROWS)
        .collect();
    let cols = rows
        .iter()
        .filter_map(|row| row.iter().rposition(|cell| !cell.trim().is_empty()))
        .max()?
        + 1;
    let cols = cols.min(MAX_TABLE_COLS);
    for row in &mut rows {
        row.truncate(cols);
        row.resize(cols, String::new());
        // A leading space would shift the cell off its column.
        for cell in row.iter_mut() {
            let trimmed = cell.trim();
            if trimmed.len() != cell.len() {
                *cell = trimmed.to_string();
            }
        }
    }
    Some(MdBlock::Table { rows, header })
}

// --- RTF ----------------------------------------------------------------

/// Groups whose text is not the document's (tables of fonts and colours,
/// metadata, pictures, field codes).
const SKIPPED: [&str; 22] = [
    "fonttbl", "colortbl", "stylesheet", "info", "pict", "header", "footer", "headerl", "headerr", "footerl",
    "footerr", "headerf", "footerf", "listtable", "listoverridetable", "themedata", "colorschememapping",
    "datastore", "latentstyles", "generator", "fldinst", "object",
];

/// The paragraphs of an RTF, bold and italics kept.
fn rtf(bytes: &[u8]) -> Vec<MdBlock> {
    #[derive(Clone, Copy)]
    struct Group {
        skip: bool,
        strong: bool,
        emph: bool,
        /// Characters standing in for each `\u` that follows.
        fallback: usize,
    }
    let mut stack = vec![Group { skip: false, strong: false, emph: false, fallback: 1 }];
    let mut blocks = Vec::new();
    let mut spans: Vec<MdSpan> = Vec::new();
    // Fallback characters still to drop after a `\u`.
    let mut drop = 0usize;
    let mut overflow_depth = 0usize;
    // Whether the group just opened, so its first control word can name a destination.
    let mut fresh = false;
    let mut i = 0;
    let end_paragraph = |blocks: &mut Vec<MdBlock>, spans: &mut Vec<MdSpan>| {
        let taken = std::mem::take(spans);
        if taken.iter().any(|s| !s.text.trim().is_empty()) {
            blocks.push(MdBlock::Paragraph(taken));
        }
    };
    while i < bytes.len() {
        let state = *stack.last().expect("the outer group is never popped");
        let emit = |c: char, spans: &mut Vec<MdSpan>, drop: &mut usize| {
            if *drop > 0 {
                *drop -= 1;
            } else if !state.skip {
                let mut buf = [0u8; 4];
                push(spans, c.encode_utf8(&mut buf), state.strong, state.emph);
            }
        };
        match bytes[i] {
            b'{' => {
                if stack.len() < 128 {
                    stack.push(state);
                } else {
                    overflow_depth += 1;
                }
                fresh = true;
                i += 1;
                continue;
            }
            b'}' => {
                if overflow_depth > 0 {
                    overflow_depth -= 1;
                } else if stack.len() > 1 {
                    stack.pop();
                }
                i += 1;
            }
            b'\\' => {
                i += 1;
                let Some(&next) = bytes.get(i) else { break };
                if next.is_ascii_alphabetic() {
                    let start = i;
                    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    let word = std::str::from_utf8(&bytes[start..i]).unwrap_or("");
                    let num_start = i;
                    if i < bytes.len() && (bytes[i] == b'-' || bytes[i].is_ascii_digit()) {
                        i += 1;
                        while i < bytes.len() && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                    let number: Option<i32> = std::str::from_utf8(&bytes[num_start..i]).ok().and_then(|n| n.parse().ok());
                    // A space after a control word belongs to it.
                    if bytes.get(i) == Some(&b' ') {
                        i += 1;
                    }
                    let top = stack.last_mut().expect("outer group");
                    if fresh && SKIPPED.contains(&word) {
                        top.skip = true;
                    }
                    match word {
                        "par" | "sect" | "page" => end_paragraph(&mut blocks, &mut spans),
                        "line" => emit('\n', &mut spans, &mut drop),
                        "tab" => emit('\t', &mut spans, &mut drop),
                        "cell" => emit('\t', &mut spans, &mut drop),
                        "row" => end_paragraph(&mut blocks, &mut spans),
                        "b" => top.strong = number != Some(0),
                        "i" => top.emph = number != Some(0),
                        "plain" => {
                            top.strong = false;
                            top.emph = false;
                        }
                        "uc" => top.fallback = number.unwrap_or(1).max(0) as usize,
                        "u" => {
                            let code = number.unwrap_or(0);
                            let code = if code < 0 { code + 65536 } else { code } as u32;
                            let fallback = top.fallback;
                            emit(char::from_u32(code).unwrap_or('\u{fffd}'), &mut spans, &mut drop);
                            drop = fallback;
                        }
                        _ => {}
                    }
                } else {
                    i += 1;
                    match next {
                        b'*' => {
                            if fresh {
                                stack.last_mut().expect("outer group").skip = true;
                            }
                        }
                        b'\'' => {
                            let hex = bytes.get(i..i + 2).and_then(|h| std::str::from_utf8(h).ok());
                            if let Some(byte) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                                emit(cp1252(byte), &mut spans, &mut drop);
                                i += 2;
                            }
                        }
                        b'~' => emit('\u{a0}', &mut spans, &mut drop),
                        b'_' => emit('-', &mut spans, &mut drop),
                        b'\n' | b'\r' => end_paragraph(&mut blocks, &mut spans),
                        b'\\' | b'{' | b'}' => emit(next as char, &mut spans, &mut drop),
                        _ => {}
                    }
                }
            }
            b'\r' | b'\n' => i += 1,
            byte => {
                emit(cp1252(byte), &mut spans, &mut drop);
                i += 1;
            }
        }
        fresh = false;
    }
    end_paragraph(&mut blocks, &mut spans);
    blocks
}

fn push(spans: &mut Vec<MdSpan>, text: &str, strong: bool, emph: bool) {
    match spans.last_mut() {
        Some(last) if last.strong == strong && last.emph == emph => last.text.push_str(text),
        _ => spans.push(MdSpan { text: text.to_string(), strong, emph, code: false }),
    }
}

/// Windows-1252, the code page RTF and old Office files assume.
fn cp1252(byte: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}',
        '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
    ];
    match byte {
        0x80..=0x9f => HIGH[usize::from(byte - 0x80)],
        _ => char::from(byte),
    }
}

// --- Old binary formats -------------------------------------------------

/// The text an old `.doc`, `.xls` or `.ppt` holds, found as runs of
/// readable characters (UTF-16 and Windows-1252): no layout, but the words.
fn legacy_text(bytes: &[u8]) -> Vec<MdBlock> {
    let readable = |c: char| c == '\t' || c == '\r' || c == '\n' || (!c.is_control() && c != '\u{fffd}');
    let mut runs: Vec<(usize, String)> = Vec::new();
    // UTF-16LE, where Word 97 and later keep text with accents.
    for offset in 0..2 {
        let mut run = String::new();
        let mut start = offset;
        let mut at = offset;
        while at + 1 < bytes.len() {
            let unit = u16::from_le_bytes([bytes[at], bytes[at + 1]]);
            match char::from_u32(u32::from(unit)).filter(|&c| readable(c) && (unit < 0x0250 || (0x2000..0x2070).contains(&unit))) {
                Some(c) => run.push(c),
                None => {
                    keep(&mut runs, start, std::mem::take(&mut run));
                    start = at + 2;
                }
            }
            at += 2;
        }
        keep(&mut runs, start, run);
    }
    // One byte per character, as older files and short strings are stored.
    let mut run = String::new();
    let mut start = 0;
    for (at, &byte) in bytes.iter().enumerate() {
        let c = cp1252(byte);
        if (0x20..0x7f).contains(&byte) || byte >= 0xa0 || matches!(byte, b'\t' | b'\r' | b'\n') {
            run.push(c);
        } else {
            keep(&mut runs, start, std::mem::take(&mut run));
            start = at + 1;
        }
    }
    keep(&mut runs, start, run);
    runs.sort_by_key(|(at, _)| *at);
    let mut seen = std::collections::HashSet::new();
    runs.into_iter()
        .flat_map(|(_, text)| text.split(['\r', '\n']).map(str::trim).map(str::to_string).collect::<Vec<_>>())
        .filter(|line| words(line) >= 4 && seen.insert(line.clone()))
        .map(|text| MdBlock::Paragraph(vec![MdSpan { text, ..MdSpan::default() }]))
        .collect()
}

fn paragraphs(lines: Vec<String>) -> Vec<MdBlock> {
    lines.into_iter().map(|text| MdBlock::Paragraph(vec![MdSpan { text, ..MdSpan::default() }])).collect()
}

/// The words in an old `.xls`'s cells: its table of shared strings (BIFF8's
/// SST record), found where it sits in the file.
/// shortcut: strings past the first 8 KB record (in CONTINUE records) are
/// left out; enough for a preview, read them if a long sheet looks cut.
fn xls_strings(bytes: &[u8]) -> Vec<String> {
    let u16_at = |at: usize| bytes.get(at..at + 2).map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])));
    let u32_at = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let mut from = 0;
    while let Some(found) = bytes.get(from..).and_then(|rest| rest.windows(2).position(|w| w == [0xfc, 0x00])) {
        let start = from + found;
        from = start + 1;
        let (Some(size), Some(total), Some(unique)) = (u16_at(start + 2), u32_at(start + 4), u32_at(start + 8)) else {
            break;
        };
        if size < 8 || unique == 0 || unique > total {
            continue;
        }
        let end = (start + 4 + size).min(bytes.len());
        let mut strings = Vec::new();
        let mut at = start + 12;
        let mut garbage = false;
        while strings.len() < unique && at + 3 <= end {
            let (Some(len), flags) = (u16_at(at), bytes[at + 2]) else { break };
            // Only "wide", "extended" and "rich" exist: anything else is not a string.
            if flags & !0x0d != 0 {
                garbage = true;
                break;
            }
            at += 3;
            let runs = if flags & 8 != 0 { at += 2; u16_at(at - 2).unwrap_or(0) } else { 0 };
            let extra = if flags & 4 != 0 { at += 4; u32_at(at - 4).unwrap_or(0) } else { 0 };
            let wide = flags & 1 != 0;
            let stop = at + len * if wide { 2 } else { 1 };
            let Some(chars) = bytes.get(at..stop).filter(|_| stop <= end) else { break };
            strings.push(if wide {
                String::from_utf16_lossy(&chars.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())
            } else {
                chars.iter().map(|&b| cp1252(b)).collect()
            });
            at += chars.len() + runs * 4 + extra;
        }
        // A real table ends where its record does, or goes on in a CONTINUE
        // record (0x3c); a stray 0xfc 0x00 elsewhere almost never lines up.
        let whole = strings.len() == unique && at == end;
        let continued = u16_at(start + 4 + size) == Some(0x3c);
        if !garbage && !strings.is_empty() && (whole || continued) {
            return strings.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        }
    }
    Vec::new()
}

/// A run worth keeping: long, and mostly letters and spaces.
fn keep(runs: &mut Vec<(usize, String)>, at: usize, run: String) {
    let chars = run.chars().count();
    let letters = run.chars().filter(|c| c.is_alphabetic() || *c == ' ').count();
    if chars >= 12 && letters * 10 >= chars * 8 {
        runs.push((at, run));
    }
}

fn words(line: &str) -> usize {
    line.split_whitespace().filter(|w| w.chars().filter(|c| c.is_alphabetic()).count() >= 2).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(blocks: &[MdBlock]) -> Vec<String> {
        blocks.iter().filter_map(plain).collect()
    }

    #[test]
    fn rtf_keeps_text_accents_and_style() {
        let source = br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0 Arial;}}{\colortbl;\red0\green0\blue0;}{\*\generator Word;}
\f0 Ol\'e1, {\b mundo}!\par
Segunda \u8212? linha\line quebrada\par
{\field{\*\fldinst HYPERLINK x}{\fldrslt link}}\par}";
        let blocks = rtf(source);
        assert_eq!(texts(&blocks), ["Olá, mundo!", "Segunda — linha\nquebrada", "link"]);
        let MdBlock::Paragraph(first) = &blocks[0] else { panic!() };
        assert!(first.iter().any(|s| s.strong && s.text == "mundo"));
    }

    #[test]
    fn old_binaries_give_their_words() {
        let mut bytes = vec![0u8, 1, 2, 0xd0, 0xcf];
        for unit in "Relatório anual de vendas\r".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(&[0, 0, 7, 9]);
        bytes.extend_from_slice(b"Times New Roman");
        bytes.extend_from_slice(&[0, 3]);
        bytes.extend_from_slice(b"Texto antigo em uma linha");
        assert_eq!(texts(&legacy_text(&bytes)), ["Relatório anual de vendas", "Texto antigo em uma linha"]);
    }

    #[test]
    fn old_sheets_give_their_cells() {
        // BOF, then an SST with a plain string and one in UTF-16.
        let mut bytes = vec![0x09, 0x08, 0x02, 0x00, 0x00, 0x06];
        let mut sst = Vec::new();
        sst.extend_from_slice(&3u32.to_le_bytes());
        sst.extend_from_slice(&2u32.to_le_bytes());
        sst.extend_from_slice(&[4, 0, 0]);
        sst.extend_from_slice(b"Kind");
        sst.extend_from_slice(&[4, 0, 1]);
        for unit in "Nota".encode_utf16() {
            sst.extend_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(&[0xfc, 0x00]);
        bytes.extend_from_slice(&(sst.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&sst);
        assert_eq!(xls_strings(&bytes), ["Kind", "Nota"]);
        assert!(xls_strings(b"no table here").is_empty());

        // A record field that happens to read 0xfc 0x00 before the real
        // table: its "strings" do not end with their record, so it is passed.
        let mut fake = vec![0xfc, 0x00, 0x10, 0x00, 1, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, b'z', b'z', 0, 0, 0];
        fake.extend_from_slice(&bytes);
        assert_eq!(xls_strings(&fake), ["Kind", "Nota"]);
    }

    #[test]
    fn deep_xml_is_refused_before_parsing() {
        assert_eq!(qk_media::epub::xml_depth(r#"<?xml version="1.0"?><!-- <a><a> --><a x="1>2"><b/><c><![CDATA[<d><d>]]></c></a>"#), 2);
        assert_eq!(qk_media::epub::xml_depth(r#"<?pi foo=">" bar="<a>"?><root/>"#), 0);
        assert_eq!(qk_media::epub::xml_depth(r#"<a><?pi foo=">" bar="<a>"?><b></b></a>"#), 2);
        let deep = format!("<p>{}x{}</p>", "<s>".repeat(50_000), "</s>".repeat(50_000));
        assert!(parse_xml(&deep).is_err());
        assert!(parse_xml("<a><b/></a>").is_ok());
    }

    #[test]
    fn tables_lose_empty_rows_and_columns() {
        let rows = vec![vec!["a".into(), "".into(), "".into()], vec!["".into(), "".into()], vec!["b".into(), "c".into()]];
        let Some(MdBlock::Table { rows, .. }) = table_block(rows, false) else { panic!() };
        assert_eq!(rows, [vec!["a", ""], vec!["b", "c"]]);
        assert!(table_block(vec![vec!["".into()]], false).is_none());
        let wide = vec![(0..200).map(|i| format!("c{i}")).collect::<Vec<_>>()];
        let Some(MdBlock::Table { rows, .. }) = table_block(wide, false) else { panic!() };
        assert_eq!(rows[0].len(), MAX_TABLE_COLS);
    }
}
