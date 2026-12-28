//! Markdown read into blocks the pane and Quick Look draw formatted. Raw
//! HTML is shown as text, never rendered, and nothing is fetched.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use qk_ui::{MarkdownDoc, MdBlock, MdSpan};

/// The style the text being read has now.
#[derive(Default, Clone, Copy)]
struct Style {
    strong: bool,
    emph: bool,
}

/// Where the text being read goes once its block ends.
enum Open {
    Heading(u8),
    Paragraph,
    Code { lang: String },
}

pub fn parse(source: String) -> MarkdownDoc {
    let mut blocks = Vec::new();
    let mut spans: Vec<MdSpan> = Vec::new();
    let mut style = Style::default();
    let mut open: Option<Open> = None;
    let mut code = String::new();
    // Each list open, with its next number when it is ordered.
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut quote = 0usize;
    // An item's text, kept until the item ends or a nested list starts.
    let mut item: Option<Option<u64>> = None;
    // The table being read, row by row.
    let mut table: Option<Vec<Vec<String>>> = None;

    let text = |spans: &mut Vec<MdSpan>, text: &str, style: Style, code: bool| {
        spans.push(MdSpan { text: text.to_string(), strong: style.strong, emph: style.emph, code });
    };
    let flush = |blocks: &mut Vec<MdBlock>, spans: &mut Vec<MdSpan>, item: &mut Option<Option<u64>>, depth: usize, quote: usize| {
        if spans.is_empty() {
            return;
        }
        let spans = std::mem::take(spans);
        blocks.push(match item.take() {
            Some(number) => MdBlock::Item { depth: depth.saturating_sub(1) as u8, number, spans },
            None if quote > 0 => MdBlock::Quote(spans),
            None => MdBlock::Paragraph(spans),
        });
    };

    for event in Parser::new_ext(&source, Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                open = Some(Open::Heading(heading(level)));
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(Open::Heading(level)) = open.take() {
                    blocks.push(MdBlock::Heading { level, spans: std::mem::take(&mut spans) });
                }
            }
            Event::Start(Tag::Paragraph) => {
                // A loose item's second paragraph starts on a line of its own.
                if item.is_some() && !spans.is_empty() {
                    text(&mut spans, "\n", style, false);
                }
                if open.is_none() {
                    open = Some(Open::Paragraph);
                }
            }
            Event::End(TagEnd::Paragraph) => {
                open = None;
                if item.is_none() {
                    flush(&mut blocks, &mut spans, &mut item, lists.len(), quote);
                }
            }
            Event::Start(Tag::List(first)) => {
                flush(&mut blocks, &mut spans, &mut item, lists.len(), quote);
                lists.push(first);
            }
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                let number = lists.last_mut().and_then(|n| {
                    let now = *n;
                    if let Some(next) = n.as_mut() {
                        *next += 1;
                    }
                    now
                });
                item = Some(number);
            }
            Event::End(TagEnd::Item) => {
                if item.is_some() {
                    flush(&mut blocks, &mut spans, &mut item, lists.len(), quote);
                }
                item = None;
            }
            Event::Start(Tag::BlockQuote(_)) => quote += 1,
            Event::End(TagEnd::BlockQuote(_)) => quote = quote.saturating_sub(1),
            Event::Start(Tag::CodeBlock(kind)) => {
                flush(&mut blocks, &mut spans, &mut item, lists.len(), quote);
                let lang = match kind {
                    CodeBlockKind::Fenced(lang) => lang.to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                open = Some(Open::Code { lang });
                code.clear();
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(Open::Code { lang }) = open.take() {
                    blocks.push(MdBlock::Code { lang, text: code.trim_end_matches('\n').to_string() });
                }
            }
            Event::Start(Tag::Strong) => style.strong = true,
            Event::End(TagEnd::Strong) => style.strong = false,
            Event::Start(Tag::Emphasis) => style.emph = true,
            Event::End(TagEnd::Emphasis) => style.emph = false,
            Event::Text(t) => match open {
                Some(Open::Code { .. }) => code.push_str(&t),
                _ => text(&mut spans, &t, style, false),
            },
            Event::Code(t) => text(&mut spans, &t, style, true),
            // Shown as written: a preview never renders HTML.
            Event::Html(t) | Event::InlineHtml(t) => match open {
                Some(Open::Code { .. }) => code.push_str(&t),
                _ => text(&mut spans, &t, style, false),
            },
            // An HTML block is a block of its own, its lines kept apart.
            Event::Start(Tag::HtmlBlock) => flush(&mut blocks, &mut spans, &mut item, lists.len(), quote),
            Event::End(TagEnd::HtmlBlock) => {
                if let Some(last) = spans.last_mut() {
                    last.text.truncate(last.text.trim_end().len());
                }
                flush(&mut blocks, &mut spans, &mut item, lists.len(), quote);
            }
            Event::Start(Tag::Table(_)) => {
                flush(&mut blocks, &mut spans, &mut item, lists.len(), quote);
                table = Some(Vec::new());
            }
            Event::Start(Tag::TableHead) | Event::Start(Tag::TableRow) => {
                if let Some(rows) = table.as_mut() {
                    rows.push(Vec::new());
                }
            }
            Event::End(TagEnd::TableCell) => {
                let cell: String = std::mem::take(&mut spans).into_iter().map(|s| s.text).collect();
                if let Some(row) = table.as_mut().and_then(|rows| rows.last_mut()) {
                    row.push(cell);
                }
            }
            Event::End(TagEnd::Table) => {
                if let Some(rows) = table.take() {
                    if let Some(block) = super::office::table_block(rows, true) {
                        blocks.push(block);
                    }
                }
            }
            Event::SoftBreak => text(&mut spans, " ", style, false),
            Event::HardBreak => text(&mut spans, "\n", style, false),
            Event::Rule => {
                flush(&mut blocks, &mut spans, &mut item, lists.len(), quote);
                blocks.push(MdBlock::Rule);
            }
            Event::TaskListMarker(done) => text(&mut spans, if done { "☑ " } else { "☐ " }, style, false),
            _ => {}
        }
    }
    flush(&mut blocks, &mut spans, &mut item, lists.len(), quote);
    let lines = source.lines().count();
    MarkdownDoc { blocks, source: source.into(), lines }
}

fn heading(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(spans: &[MdSpan]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn reads_the_blocks_of_a_document() {
        let doc = parse(
            "# Roteiro VSL\n\nTexto com **negrito**, *ênfase* e `código`.\n\n- um\n- dois\n  1. dentro\n\n> citação\n\n```rust\nfn main() {}\n```\n\n---\n<b>sem html</b>\n"
                .to_string(),
        );
        let b = &doc.blocks;
        assert!(matches!(&b[0], MdBlock::Heading { level: 1, spans } if plain(spans) == "Roteiro VSL"));
        let MdBlock::Paragraph(p) = &b[1] else { panic!("{:?}", b[1]) };
        assert_eq!(plain(p), "Texto com negrito, ênfase e código.");
        assert!(p.iter().any(|s| s.strong && s.text == "negrito"));
        assert!(p.iter().any(|s| s.emph && s.text == "ênfase"));
        assert!(p.iter().any(|s| s.code && s.text == "código"));
        assert!(matches!(&b[2], MdBlock::Item { depth: 0, number: None, spans } if plain(spans) == "um"));
        assert!(matches!(&b[3], MdBlock::Item { depth: 0, spans, .. } if plain(spans) == "dois"));
        assert!(matches!(&b[4], MdBlock::Item { depth: 1, number: Some(1), spans } if plain(spans) == "dentro"));
        assert!(matches!(&b[5], MdBlock::Quote(spans) if plain(spans) == "citação"));
        assert!(matches!(&b[6], MdBlock::Code { lang, text } if lang == "rust" && text == "fn main() {}"));
        assert!(matches!(&b[7], MdBlock::Rule));
        assert!(matches!(&b[8], MdBlock::Paragraph(spans) if plain(spans).contains("<b>")));
        assert!(doc.source.starts_with("# Roteiro"));
        assert_eq!(doc.lines, 16);
    }

    #[test]
    fn html_tables_and_loose_items_stay_apart() {
        let doc = parse(
            "<p align=\"center\">\n  <img src=\"logo.png\">\n</p>\n\n# Projeto\n\n| Nome | Idade |\n|---|---|\n| Ana | 30 |\n\n- Primeiro.\n\n  Segundo.\n"
                .to_string(),
        );
        let b = &doc.blocks;
        assert!(matches!(&b[0], MdBlock::Paragraph(s) if plain(s).starts_with("<p align") && plain(s).ends_with("</p>")));
        assert!(matches!(&b[1], MdBlock::Heading { level: 1, spans } if plain(spans) == "Projeto"));
        assert!(matches!(&b[2], MdBlock::Table { rows, header: true } if rows == &[vec!["Nome", "Idade"], vec!["Ana", "30"]]));
        assert!(matches!(&b[3], MdBlock::Item { spans, .. } if plain(spans) == "Primeiro.\nSegundo."));
        assert_eq!(b.len(), 4);
    }
}
