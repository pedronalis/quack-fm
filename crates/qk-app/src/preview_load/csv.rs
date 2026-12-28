//! CSV and TSV previews as formatted tables, retaining raw source for Tab toggle.

use std::path::Path;

use qk_ui::{MarkdownDoc, PreviewBody};

use super::office::table_block;
use super::{extension, read_text};

const MAX_ROWS: usize = 1000;
const MAX_COLS: usize = 60;
const MAX_CELL_CHARS: usize = 1000;

pub fn load(path: &Path) -> PreviewBody {
    let (source, truncated) = match read_text(path) {
        Ok(read) => read,
        Err(err) => return PreviewBody::Nothing(trf!("Could not read the file: {err}", "Não foi possível ler o arquivo: {err}")),
    };
    let lines = source.lines().count();
    let sample = if truncated {
        source.rsplit_once('\n').map_or(source.as_str(), |(head, _)| head)
    } else {
        source.as_str()
    };
    let delimiter = if extension(path) == "tsv" { b'\t' } else { detect_delimiter(sample) };
    let rows = parse_delimited(sample, delimiter);
    let has_table = rows.iter().any(|row| row.len() > 1);
    let table = has_table.then(|| table_block(rows, true)).flatten();
    match table {
        Some(block) => PreviewBody::Markdown(std::sync::Arc::new(MarkdownDoc {
            blocks: vec![block],
            source: source.into(),
            lines,
        })),
        None => PreviewBody::Text { body: source.into(), lines, truncated },
    }
}

fn detect_delimiter(text: &str) -> u8 {
    let mut commas = 0usize;
    let mut semis = 0usize;
    let mut in_quotes = false;
    let mut lines = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && lines < 10 {
        match bytes[i] {
            b'"' => {
                if in_quotes && bytes.get(i + 1) == Some(&b'"') {
                    i += 1;
                } else {
                    in_quotes = !in_quotes;
                }
            }
            b',' if !in_quotes => commas += 1,
            b';' if !in_quotes => semis += 1,
            b'\n' if !in_quotes => lines += 1,
            _ => {}
        }
        i += 1;
    }
    if semis > commas && semis > 0 { b';' } else { b',' }
}

fn parse_delimited(text: &str, delimiter: u8) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut in_quotes = false;
    let mut at_start = true;
    let bytes = text.as_bytes();
    let mut i = 0usize;

    let push_cell = |row: &mut Vec<String>, cell: &mut String| {
        if row.len() < MAX_COLS {
            row.push(clip(std::mem::take(cell)));
        } else {
            cell.clear();
        }
    };

    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            if b == b'"' {
                if bytes.get(i + 1) == Some(&b'"') {
                    cell.push('"');
                    i += 2;
                    continue;
                }
                in_quotes = false;
            } else {
                let ch = utf8_char_at(text, i);
                cell.push(ch);
                i += ch.len_utf8();
                continue;
            }
            i += 1;
            continue;
        }
        if at_start && b == b'"' {
            in_quotes = true;
            at_start = false;
            i += 1;
            continue;
        }
        if b == delimiter {
            push_cell(&mut row, &mut cell);
            at_start = true;
            i += 1;
            continue;
        }
        if b == b'\r' || b == b'\n' {
            if b == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
            push_cell(&mut row, &mut cell);
            if !row.is_empty() {
                rows.push(std::mem::take(&mut row));
                if rows.len() >= MAX_ROWS {
                    return rows;
                }
            }
            at_start = true;
            i += 1;
            continue;
        }
        at_start = false;
        let ch = utf8_char_at(text, i);
        cell.push(ch);
        i += ch.len_utf8();
    }
    if !cell.is_empty() || !row.is_empty() {
        push_cell(&mut row, &mut cell);
        if !row.is_empty() && rows.len() < MAX_ROWS {
            rows.push(row);
        }
    }
    rows
}

fn utf8_char_at(text: &str, idx: usize) -> char {
    text[idx..].chars().next().unwrap_or(char::REPLACEMENT_CHARACTER)
}

fn clip(mut s: String) -> String {
    if let Some((at, _)) = s.char_indices().nth(MAX_CELL_CHARS) {
        s.truncate(at);
        s.push('…');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use qk_ui::MdBlock;

    #[test]
    fn parses_commas_quotes_and_brazilian_semicolons() {
        let dir = tempfile::tempdir().unwrap();
        let csv_path = dir.path().join("dados.csv");
        std::fs::write(
            &csv_path,
            "nome;cidade;nota\n\"Silva, Maria\";\"São \"\"Paulo\"\"\";9,5\nJoão;Curitiba;8,0\n",
        )
        .unwrap();
        let PreviewBody::Markdown(doc) = load(&csv_path) else {
            panic!("expected table markdown doc");
        };
        assert_eq!(doc.lines, 3);
        let [MdBlock::Table { rows, header }] = doc.blocks.as_slice() else {
            panic!("expected single table block");
        };
        assert!(*header);
        assert_eq!(
            rows,
            &vec![
                vec!["nome", "cidade", "nota"],
                vec!["Silva, Maria", "São \"Paulo\"", "9,5"],
                vec!["João", "Curitiba", "8,0"],
            ]
        );
    }

    #[test]
    fn parses_tsv_and_falls_back_when_single_column() {
        let dir = tempfile::tempdir().unwrap();
        let tsv = dir.path().join("lista.tsv");
        std::fs::write(&tsv, "a\tb\n1\t2\n").unwrap();
        assert!(matches!(load(&tsv), PreviewBody::Markdown(_)));

        let single = dir.path().join("uma.csv");
        std::fs::write(&single, "apenas uma linha sem separador\n").unwrap();
        assert!(matches!(load(&single), PreviewBody::Text { .. }));
    }
}
