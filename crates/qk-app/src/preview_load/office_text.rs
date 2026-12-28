//! The text of a Word, Writer or presentation file, read straight from its
//! XML. Headings, lists, tables, bold and italics survive; page layout,
//! pictures and fonts don't.

use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use qk_ui::{MarkdownDoc, MdBlock, MdSpan};
use roxmltree::{Document, Node};

use super::epub::part;
use super::office::{doc, parse_xml, table_block};

/// A longer document is cut here; the PDF path has no such limit.
const MAX_BLOCKS: usize = 5000;

pub fn read(path: &Path) -> Result<MarkdownDoc, String> {
    let mut zip = ::zip::ZipArchive::new(BufReader::new(File::open(path).map_err(|e| e.to_string())?))
        .map_err(|e| e.to_string())?;
    let blocks = match super::extension(path).as_str() {
        "docx" | "docm" => {
            let styles = part(&mut zip, "word/styles.xml").ok();
            docx(&part(&mut zip, "word/document.xml")?, styles.as_deref())?
        }
        "pptx" => {
            let mut slides: Vec<(u32, String)> = zip
                .file_names()
                .filter_map(|name| {
                    let n = name.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?.parse().ok()?;
                    Some((n, name.to_string()))
                })
                .collect();
            slides.sort();
            // One slide in memory at a time, and only until the preview is full.
            let mut blocks = Vec::new();
            for (index, (_, name)) in slides.iter().take(MAX_SLIDES).enumerate() {
                let Ok(xml) = part(&mut zip, name) else { continue };
                pptx_slide(index, &xml, &mut blocks)?;
                if blocks.len() >= MAX_BLOCKS {
                    break;
                }
            }
            blocks
        }
        "odt" | "odp" => odf(&part(&mut zip, "content.xml")?)?,
        _ => return Err(tr!("no text reader for this format", "formato sem leitor de texto").into()),
    };
    Ok(doc(blocks, MAX_BLOCKS))
}

fn parse(xml: &str) -> Result<Document<'_>, String> {
    parse_xml(xml)
}

/// Slides a preview reads.
const MAX_SLIDES: usize = 500;
/// Columns a merged or repeated table cell may spread over.
const MAX_SPAN: usize = 64;

fn named<'a, 'n>(node: Node<'a, 'a>, name: &'n str) -> impl Iterator<Item = Node<'a, 'a>> + use<'a, 'n> {
    node.children().filter(move |n| n.tag_name().name() == name)
}

fn child<'a>(node: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    named(node, name).next()
}

/// An attribute by its local name, whatever its namespace.
fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes().find(|a| a.name() == name).map(|a| a.value())
}

/// Adds `text` in `style`, merged into the last span when the style is the same.
fn push(spans: &mut Vec<MdSpan>, text: &str, strong: bool, emph: bool) {
    if text.is_empty() {
        return;
    }
    match spans.last_mut() {
        Some(last) if last.strong == strong && last.emph == emph => last.text.push_str(text),
        _ => spans.push(MdSpan { text: text.to_string(), strong, emph, code: false }),
    }
}

fn has_text(spans: &[MdSpan]) -> bool {
    spans.iter().any(|s| !s.text.trim().is_empty())
}

// --- Word ---------------------------------------------------------------

/// Heading level of each paragraph style: by its name ("heading 2",
/// "Title") or its outline level, since ids are localized ("Ttulo1").
fn docx_headings(styles: &str) -> HashMap<String, u8> {
    let mut levels = HashMap::new();
    let Ok(doc) = parse(styles) else { return levels };
    for style in doc.root_element().children().filter(|n| n.tag_name().name() == "style") {
        let Some(id) = attr(style, "styleId") else { continue };
        let name = child(style, "name").and_then(|n| attr(n, "val")).unwrap_or("").to_ascii_lowercase();
        let outline = child(style, "pPr").and_then(|p| child(p, "outlineLvl")).and_then(|o| attr(o, "val")?.parse::<u8>().ok());
        let level = if name == "title" {
            Some(1)
        } else if let Some(n) = name.strip_prefix("heading ").and_then(|n| n.parse::<u8>().ok()) {
            Some(n)
        } else {
            outline.map(|o| o + 1)
        };
        if let Some(level) = level {
            levels.insert(id.to_string(), level.clamp(1, 6));
        }
    }
    levels
}

fn docx(xml: &str, styles: Option<&str>) -> Result<Vec<MdBlock>, String> {
    let headings = styles.map(docx_headings).unwrap_or_default();
    let doc = parse(xml)?;
    let body = doc.descendants().find(|n| n.tag_name().name() == "body").ok_or(tr!("the document has no body", "documento sem corpo"))?;
    let mut blocks = Vec::new();
    docx_flow(body, &headings, &mut blocks);
    Ok(blocks)
}

/// Paragraphs and tables under `node`, in order, those inside content
/// controls (a cover page, a table of contents, a form) and text boxes too.
fn docx_flow(node: Node, headings: &HashMap<String, u8>, blocks: &mut Vec<MdBlock>) {
    for item in node.children() {
        if blocks.len() >= MAX_BLOCKS {
            return;
        }
        match item.tag_name().name() {
            "p" => {
                docx_paragraph(item, headings, blocks);
                for text_box in item.descendants().filter(|n| n.tag_name().name() == "txbxContent") {
                    // A box inside a box is reached from its own box, and the
                    // VML fallback repeats what the drawing already holds.
                    let nested = text_box.ancestors().skip(1).take_while(|a| *a != item).any(|a| {
                        matches!(a.tag_name().name(), "txbxContent" | "Fallback")
                    });
                    if !nested {
                        docx_flow(text_box, headings, blocks);
                    }
                }
            }
            "tbl" => blocks.extend(docx_table(item)),
            "sdt" => {
                if let Some(content) = child(item, "sdtContent") {
                    docx_flow(content, headings, blocks);
                }
            }
            "customXml" | "smartTag" => docx_flow(item, headings, blocks),
            _ => {}
        }
    }
}

/// A Word table, a merged cell taking as many columns as it spans.
fn docx_table(table: Node) -> Option<MdBlock> {
    let rows = named(table, "tr")
        .map(|row| {
            let mut cells = Vec::new();
            let mut cell_nodes: Vec<Node> = Vec::new();
            for item in row.children() {
                match item.tag_name().name() {
                    "tc" => cell_nodes.push(item),
                    // A cell wrapped in a content control.
                    "sdt" => cell_nodes.extend(child(item, "sdtContent").into_iter().flat_map(|c| named(c, "tc"))),
                    _ => {}
                }
            }
            for cell in cell_nodes {
                let text = cell
                    .descendants()
                    .filter(|n| n.tag_name().name() == "p")
                    .map(|p| spans_text(&docx_spans(p)))
                    .collect::<Vec<_>>()
                    .join("\n");
                let span = child(cell, "tcPr")
                    .and_then(|pr| child(pr, "gridSpan"))
                    .and_then(|g| attr(g, "val")?.parse::<usize>().ok())
                    .unwrap_or(1)
                    .clamp(1, MAX_SPAN);
                cells.push(text);
                cells.extend(std::iter::repeat_n(String::new(), span - 1));
            }
            cells
        })
        .collect();
    table_block(rows, false)
}

fn docx_paragraph(p: Node, headings: &HashMap<String, u8>, blocks: &mut Vec<MdBlock>) {
    let spans = docx_spans(p);
    if !has_text(&spans) {
        return;
    }
    let props = child(p, "pPr");
    let style = props.and_then(|pr| child(pr, "pStyle")).and_then(|s| attr(s, "val"));
    let outline = props.and_then(|pr| child(pr, "outlineLvl")).and_then(|o| attr(o, "val")?.parse::<u8>().ok());
    let list = props.and_then(|pr| child(pr, "numPr"));
    if let Some(level) = style.and_then(|s| headings.get(s).copied()).or(outline.map(|o| (o + 1).clamp(1, 6))) {
        blocks.push(MdBlock::Heading { level, spans });
    } else if let Some(list) = list {
        let depth = child(list, "ilvl").and_then(|l| attr(l, "val")?.parse::<u8>().ok()).unwrap_or(0);
        blocks.push(MdBlock::Item { depth, number: None, spans });
    } else {
        blocks.push(MdBlock::Paragraph(spans));
    }
}

/// The runs of one paragraph, those inside links included.
fn docx_spans(p: Node) -> Vec<MdSpan> {
    let mut spans = Vec::new();
    for run in p.descendants().filter(|n| n.tag_name().name() == "r") {
        // A text box's paragraphs are their own.
        if run.ancestors().skip(1).find(|a| a.tag_name().name() == "p") != Some(p) {
            continue;
        }
        let props = child(run, "rPr");
        let on = |name: &str| {
            props.and_then(|pr| child(pr, name)).is_some_and(|b| !matches!(attr(b, "val"), Some("0" | "false" | "off")))
        };
        let (strong, emph) = (on("b"), on("i"));
        for part in run.children() {
            match part.tag_name().name() {
                "t" => push(&mut spans, part.text().unwrap_or(""), strong, emph),
                "tab" => push(&mut spans, "\t", strong, emph),
                "br" | "cr" => push(&mut spans, "\n", strong, emph),
                _ => {}
            }
        }
    }
    spans
}

// --- PowerPoint ---------------------------------------------------------

#[cfg(test)]
fn pptx(slides: &[String]) -> Result<Vec<MdBlock>, String> {
    let mut blocks = Vec::new();
    for (index, xml) in slides.iter().enumerate() {
        pptx_slide(index, xml, &mut blocks)?;
    }
    Ok(blocks)
}

/// One slide: its title as a heading, its text as items, its tables as tables.
fn pptx_slide(index: usize, xml: &str, blocks: &mut Vec<MdBlock>) -> Result<(), String> {
    {
        let doc = parse(xml)?;
        let mut title: Option<Vec<MdSpan>> = None;
        let mut body = Vec::new();
        for shape in doc.descendants().filter(|n| n.tag_name().name() == "sp") {
            let kind = shape.descendants().find(|n| n.tag_name().name() == "ph").and_then(|ph| attr(ph, "type"));
            let is_title = matches!(kind, Some("title" | "ctrTitle"));
            for para in shape.descendants().filter(|n| n.tag_name().name() == "p") {
                let mut spans = Vec::new();
                for run in para.children().filter(|n| matches!(n.tag_name().name(), "r" | "fld" | "br")) {
                    if run.tag_name().name() == "br" {
                        push(&mut spans, "\n", false, false);
                        continue;
                    }
                    let props = child(run, "rPr");
                    let on = |name: &str| props.and_then(|pr| attr(pr, name)).is_some_and(|v| v == "1" || v == "true");
                    let text: String = named(run, "t").filter_map(|t| t.text()).collect();
                    push(&mut spans, &text, on("b"), on("i"));
                }
                if !has_text(&spans) {
                    continue;
                }
                if is_title && title.is_none() {
                    title = Some(spans);
                } else {
                    let depth = child(para, "pPr").and_then(|pr| attr(pr, "lvl")?.parse::<u8>().ok()).unwrap_or(0);
                    body.push(MdBlock::Item { depth, number: None, spans });
                }
            }
        }
        let tables: Vec<MdBlock> = doc
            .descendants()
            .filter(|n| n.tag_name().name() == "tbl")
            .filter_map(|table| {
                let rows = named(table, "tr")
                    .map(|row| {
                        named(row, "tc")
                            .map(|cell| {
                                cell.descendants()
                                    .filter(|n| n.tag_name().name() == "p")
                                    .map(|p| p.descendants().filter(|n| n.tag_name().name() == "t").filter_map(|t| t.text()).collect::<String>())
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .collect()
                    })
                    .collect();
                table_block(rows, false)
            })
            .collect();
        if index > 0 {
            blocks.push(MdBlock::Rule);
        }
        let heading = title.unwrap_or_else(|| vec![MdSpan { text: format!("Slide {}", index + 1), ..MdSpan::default() }]);
        blocks.push(MdBlock::Heading { level: 2, spans: heading });
        blocks.extend(body);
        blocks.extend(tables);
    }
    Ok(())
}

// --- OpenDocument -------------------------------------------------------

/// Bold and italic of each automatic text style.
fn odf_styles(doc: &Document) -> HashMap<String, (bool, bool)> {
    let mut styles = HashMap::new();
    for style in doc.descendants().filter(|n| n.tag_name().name() == "style" && n.has_attribute(("urn:oasis:names:tc:opendocument:xmlns:style:1.0", "name"))) {
        let Some(name) = attr(style, "name") else { continue };
        let Some(text) = child(style, "text-properties") else { continue };
        let strong = attr(text, "font-weight").is_some_and(|w| w == "bold" || w.parse::<u32>().is_ok_and(|n| n >= 600));
        let emph = attr(text, "font-style").is_some_and(|s| s == "italic" || s == "oblique");
        styles.insert(name.to_string(), (strong, emph));
    }
    styles
}

fn odf(xml: &str) -> Result<Vec<MdBlock>, String> {
    let doc = parse(xml)?;
    let styles = odf_styles(&doc);
    let body = doc.descendants().find(|n| n.tag_name().name() == "body").ok_or(tr!("the document has no body", "documento sem corpo"))?;
    let mut blocks = Vec::new();
    let pages: Vec<Node> = body.descendants().filter(|n| n.tag_name().name() == "page").collect();
    if pages.is_empty() {
        for content in body.children().filter(Node::is_element) {
            odf_flow(content, &styles, 0, &mut blocks);
        }
    } else {
        for (index, page) in pages.iter().enumerate() {
            if index > 0 {
                blocks.push(MdBlock::Rule);
            }
            let name = attr(*page, "name").filter(|n| !n.starts_with("page")).map(str::to_string);
            let text = name.unwrap_or_else(|| format!("Slide {}", index + 1));
            blocks.push(MdBlock::Heading { level: 2, spans: vec![MdSpan { text, ..MdSpan::default() }] });
            // Speaker notes are not the slide.
            for frame in page.children().filter(|n| n.tag_name().name() == "frame") {
                odf_flow(frame, &styles, 0, &mut blocks);
            }
        }
    }
    Ok(blocks)
}

/// Headings, paragraphs, lists and tables under `node`, in order.
fn odf_flow(node: Node, styles: &HashMap<String, (bool, bool)>, depth: u8, blocks: &mut Vec<MdBlock>) {
    for item in node.children().filter(Node::is_element) {
        if blocks.len() >= MAX_BLOCKS {
            return;
        }
        match item.tag_name().name() {
            "h" => {
                let spans = odf_spans(item, styles);
                if has_text(&spans) {
                    let level = attr(item, "outline-level").and_then(|l| l.parse::<u8>().ok()).unwrap_or(1).clamp(1, 6);
                    blocks.push(MdBlock::Heading { level, spans });
                }
            }
            "p" => {
                let spans = odf_spans(item, styles);
                if has_text(&spans) {
                    blocks.push(MdBlock::Paragraph(spans));
                }
            }
            "list" => odf_flow_list(item, styles, depth, blocks),
            "table" => {
                let rows = item
                    .descendants()
                    .filter(|n| n.tag_name().name() == "table-row")
                    .map(|row| {
                        // Covered cells hold a merged cell's place; repeats are spelled out.
                        row.children()
                            .filter(|n| matches!(n.tag_name().name(), "table-cell" | "covered-table-cell"))
                            .flat_map(|cell| {
                                let text = cell.children().filter(Node::is_element).map(|p| spans_text(&odf_spans(p, styles))).collect::<Vec<_>>().join("\n");
                                let repeat = attr(cell, "number-columns-repeated").and_then(|r| r.parse::<usize>().ok()).unwrap_or(1).clamp(1, MAX_SPAN);
                                std::iter::repeat_n(text, repeat)
                            })
                            .collect()
                    })
                    .collect();
                blocks.extend(table_block(rows, false));
            }
            // Sections, text boxes and frames hold more of the same.
            "section" | "text-box" | "frame" | "text" | "presentation" => odf_flow(item, styles, depth, blocks),
            _ => {}
        }
    }
}

/// A list's items at `depth`; a list inside an item sits one level in.
fn odf_flow_list(list: Node, styles: &HashMap<String, (bool, bool)>, depth: u8, blocks: &mut Vec<MdBlock>) {
    for entry in list.children().filter(|n| matches!(n.tag_name().name(), "list-item" | "list-header")) {
        for part in entry.children().filter(Node::is_element) {
            if part.tag_name().name() == "list" {
                odf_flow_list(part, styles, depth.saturating_add(1), blocks);
            } else {
                let spans = odf_spans(part, styles);
                if has_text(&spans) {
                    blocks.push(MdBlock::Item { depth, number: None, spans });
                }
            }
        }
    }
}

fn spans_text(spans: &[MdSpan]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect()
}

/// The text of a paragraph or heading, with spaces, tabs and breaks.
fn odf_spans(node: Node, styles: &HashMap<String, (bool, bool)>) -> Vec<MdSpan> {
    let mut spans = Vec::new();
    let own = attr(node, "style-name").and_then(|s| styles.get(s)).copied().unwrap_or_default();
    odf_inline(node, styles, own, &mut spans);
    spans
}

fn odf_inline(node: Node, styles: &HashMap<String, (bool, bool)>, (strong, emph): (bool, bool), spans: &mut Vec<MdSpan>) {
    for part in node.children() {
        if part.is_text() {
            push(spans, part.text().unwrap_or(""), strong, emph);
            continue;
        }
        match part.tag_name().name() {
            "s" => {
                let count = attr(part, "c").and_then(|c| c.parse::<usize>().ok()).unwrap_or(1).min(64);
                push(spans, &" ".repeat(count), strong, emph);
            }
            "tab" => push(spans, "\t", strong, emph),
            "line-break" => push(spans, "\n", strong, emph),
            // Notes and annotations are not the running text.
            "note" | "annotation" => {}
            _ => {
                let style = attr(part, "style-name").and_then(|s| styles.get(s)).copied();
                let (b, i) = style.unwrap_or_default();
                odf_inline(part, styles, (strong || b, emph || i), spans);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(block: &MdBlock) -> String {
        super::super::office::plain(block).unwrap_or_default()
    }

    const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;

    #[test]
    fn word_headings_lists_tables_and_runs() {
        let styles = format!(
            r#"<w:styles {W}><w:style w:styleId="Ttulo1"><w:name w:val="heading 1"/></w:style><w:style w:styleId="Ttulo"><w:name w:val="Title"/></w:style></w:styles>"#
        );
        let xml = format!(
            r#"<w:document {W}><w:body>
            <w:p><w:pPr><w:pStyle w:val="Ttulo"/></w:pPr><w:r><w:t>Roteiros</w:t></w:r></w:p>
            <w:p><w:pPr><w:pStyle w:val="Ttulo1"/></w:pPr><w:r><w:t>Vídeo 1</w:t></w:r></w:p>
            <w:p><w:r><w:t xml:space="preserve">Texto com </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>negrito</w:t></w:r><w:hyperlink><w:r><w:rPr><w:i/></w:rPr><w:t> e link</w:t></w:r></w:hyperlink></w:p>
            <w:p><w:pPr><w:numPr><w:ilvl w:val="1"/></w:numPr></w:pPr><w:r><w:t>item</w:t></w:r></w:p>
            <w:p/>
            <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cena</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Fala</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            </w:body></w:document>"#
        );
        let b = docx(&xml, Some(&styles)).unwrap();
        assert!(matches!(&b[0], MdBlock::Heading { level: 1, .. }) && text(&b[0]) == "Roteiros");
        assert!(matches!(&b[1], MdBlock::Heading { level: 1, .. }) && text(&b[1]) == "Vídeo 1");
        let MdBlock::Paragraph(p) = &b[2] else { panic!("{:?}", b[2]) };
        assert_eq!(spans_text(p), "Texto com negrito e link");
        assert!(p.iter().any(|s| s.strong && s.text == "negrito"));
        assert!(p.iter().any(|s| s.emph && s.text == " e link"));
        assert!(matches!(&b[3], MdBlock::Item { depth: 1, .. }));
        assert!(matches!(&b[4], MdBlock::Table { rows, header: false } if rows == &[vec!["Cena", "Fala"]]));
        assert_eq!(b.len(), 5);
    }

    #[test]
    fn word_content_controls_text_boxes_and_merged_cells() {
        let xml = format!(
            r#"<w:document {W} xmlns:mc="mc"><w:body>
            <w:sdt><w:sdtContent><w:p><w:r><w:t>Capa</w:t></w:r></w:p></w:sdtContent></w:sdt>
            <w:p><w:r><mc:AlternateContent><mc:Choice><w:txbxContent><w:p><w:r><w:t>Na caixa</w:t></w:r></w:p></w:txbxContent></mc:Choice>
              <mc:Fallback><w:txbxContent><w:p><w:r><w:t>Na caixa</w:t></w:r></w:p></w:txbxContent></mc:Fallback></mc:AlternateContent></w:r></w:p>
            <w:tbl>
              <w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Junta</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc></w:tr>
              <w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>c</w:t></w:r></w:p></w:tc></w:tr>
            </w:tbl></w:body></w:document>"#
        );
        let b = docx(&xml, None).unwrap();
        assert_eq!(text(&b[0]), "Capa");
        assert_eq!(text(&b[1]), "Na caixa");
        assert!(matches!(&b[2], MdBlock::Table { rows, .. } if rows == &[vec!["Junta", "", "C"], vec!["a", "b", "c"]]));
        assert_eq!(b.len(), 3);
    }

    #[test]
    fn slide_tables_are_read() {
        let slide = r#"<p:sld xmlns:p="p" xmlns:a="a"><p:graphicFrame><a:graphic><a:graphicData><a:tbl>
            <a:tr><a:tc><a:txBody><a:p><a:r><a:t>Mês</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>Meta</a:t></a:r></a:p></a:txBody></a:tc></a:tr>
            </a:tbl></a:graphicData></a:graphic></p:graphicFrame></p:sld>"#;
        let b = pptx(&[slide.to_string()]).unwrap();
        assert!(matches!(&b[1], MdBlock::Table { rows, .. } if rows == &[vec!["Mês", "Meta"]]));
    }

    #[test]
    fn slides_keep_their_titles_and_order() {
        let a = r#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree>
            <p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>Abertura</a:t></a:r></a:p></p:txBody></p:sp>
            <p:sp><p:txBody><a:p><a:r><a:rPr b="1"/><a:t>Gancho</a:t></a:r></a:p><a:p><a:pPr lvl="1"/><a:r><a:t>detalhe</a:t></a:r></a:p></p:txBody></p:sp>
            </p:spTree></p:cSld></p:sld>"#;
        let b2 = r#"<p:sld xmlns:p="p" xmlns:a="a"><p:sp><p:txBody><a:p><a:r><a:t>Fim</a:t></a:r></a:p></p:txBody></p:sp></p:sld>"#;
        let b = pptx(&[a.to_string(), b2.to_string()]).unwrap();
        assert_eq!(text(&b[0]), "Abertura");
        assert!(matches!(&b[1], MdBlock::Item { depth: 0, spans, .. } if spans[0].strong));
        assert!(matches!(&b[2], MdBlock::Item { depth: 1, .. }));
        assert!(matches!(&b[3], MdBlock::Rule));
        assert_eq!(text(&b[4]), "Slide 2");
        assert_eq!(text(&b[5]), "Fim");
    }

    #[test]
    fn opendocument_text_with_styles_lists_and_spaces() {
        let xml = r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="fo">
            <office:automatic-styles><style:style style:name="T1"><style:text-properties fo:font-weight="bold"/></style:style></office:automatic-styles>
            <office:body><office:text>
            <text:h text:outline-level="2">Capítulo</text:h>
            <text:p>um<text:s text:c="2"/>dois <text:span text:style-name="T1">forte</text:span><text:note><text:p>nota</text:p></text:note></text:p>
            <text:list><text:list-item><text:p>a</text:p><text:list><text:list-item><text:p>b</text:p></text:list-item></text:list></text:list-item></text:list>
            </office:text></office:body></office:document-content>"#;
        let b = odf(xml).unwrap();
        assert!(matches!(&b[0], MdBlock::Heading { level: 2, .. }) && text(&b[0]) == "Capítulo");
        let MdBlock::Paragraph(p) = &b[1] else { panic!() };
        assert_eq!(spans_text(p), "um  dois forte");
        assert!(p.iter().any(|s| s.strong && s.text == "forte"));
        assert!(matches!(&b[2], MdBlock::Item { depth: 0, .. }) && text(&b[2]) == "a");
        assert!(matches!(&b[3], MdBlock::Item { depth: 1, .. }) && text(&b[3]) == "b");
        assert_eq!(b.len(), 4);
    }

    #[test]
    fn a_broken_file_says_so() {
        assert!(docx("<w:document", None).is_err());
        assert!(read(Path::new("/nao/existe.docx")).is_err());
    }

    #[test]
    fn opendocument_tables_become_tables() {
        let xml = r#"<office:document-content xmlns:office="o" xmlns:text="t" xmlns:table="tb"><office:body><office:text>
            <table:table><table:table-row><table:table-cell><text:p>a</text:p></table:table-cell><table:table-cell><text:p>b</text:p></table:table-cell></table:table-row></table:table>
            </office:text></office:body></office:document-content>"#;
        let b = odf(xml).unwrap();
        assert!(matches!(&b[0], MdBlock::Table { rows, .. } if rows == &[vec!["a", "b"]]));
    }
}
