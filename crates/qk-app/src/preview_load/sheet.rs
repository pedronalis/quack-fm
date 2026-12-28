//! Spreadsheets (xlsx, ods) as tables, one per sheet: cell text as the
//! sheet shows it, numbers with a decimal comma, Excel dates as dates.

use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use qk_ui::{MarkdownDoc, MdBlock, MdSpan};
use roxmltree::{Document, Node};

use super::epub::part;
use super::office::{doc, parse_xml, table_block};

/// What a preview reads of each sheet.
const MAX_ROWS: usize = 1000;
const MAX_COLS: usize = 60;
const MAX_SHEETS: usize = 30;
/// Cells kept across all sheets, and characters kept of each: a preview
/// of a huge workbook stays a few MB.
const MAX_CELLS: usize = 200_000;
const MAX_CELL_CHARS: usize = 1000;
/// The last day Excel has (31/12/9999).
const MAX_SERIAL: f64 = 2_958_465.0;

/// A sheet's name and its rows of cell text.
type Sheet = (String, Vec<Vec<String>>);

pub fn read(path: &Path) -> Result<MarkdownDoc, String> {
    let mut zip = ::zip::ZipArchive::new(BufReader::new(File::open(path).map_err(|e| e.to_string())?))
        .map_err(|e| e.to_string())?;
    let mut budget = MAX_CELLS;
    // A sheet that could not be read, said when nothing else could be shown.
    let mut skipped: Option<String> = None;
    let sheets = if super::extension(path) == "ods" {
        ods(&part(&mut zip, "content.xml").map_err(too_big)?, &mut budget)?
    } else {
        let workbook = part(&mut zip, "xl/workbook.xml")?;
        let rels = part(&mut zip, "xl/_rels/workbook.xml.rels").unwrap_or_default();
        let has_strings = zip.file_names().any(|n| n == "xl/sharedStrings.xml");
        let strings = if has_strings {
            shared_strings(&part(&mut zip, "xl/sharedStrings.xml").map_err(too_big)?)
        } else {
            Vec::new()
        };
        let dates = part(&mut zip, "xl/styles.xml").map(|x| date_styles(&x)).unwrap_or_default();
        let mut sheets = Vec::new();
        for (name, target) in sheet_targets(&workbook, &rels)?.into_iter().take(MAX_SHEETS) {
            match part(&mut zip, &target) {
                Ok(xml) => sheets.push((name, xlsx_rows(&xml, &strings, &dates, &mut budget)?)),
                Err(err) => skipped = Some(too_big(err)),
            }
        }
        sheets
    };
    let many = sheets.len() > 1;
    let mut blocks = Vec::new();
    for (name, rows) in sheets {
        let Some(table) = table_block(rows, false) else { continue };
        if many {
            blocks.push(MdBlock::Heading { level: 2, spans: vec![MdSpan { text: name, ..MdSpan::default() }] });
        }
        blocks.push(table);
    }
    match skipped {
        Some(err) if blocks.is_empty() => Err(err),
        _ => Ok(doc(blocks, usize::MAX)),
    }
}

fn too_big(err: String) -> String {
    if err.contains(tr!("too large", "grande demais")) { tr!("The spreadsheet is too large to preview", "Planilha grande demais para a prévia").to_string() } else { err }
}

fn parse(xml: &str) -> Result<Document<'_>, String> {
    parse_xml(xml)
}

/// At most `MAX_CELL_CHARS` of a cell's text.
fn clip(mut text: String) -> String {
    if let Some((at, _)) = text.char_indices().nth(MAX_CELL_CHARS) {
        text.truncate(at);
        text.push('…');
    }
    text
}

fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes().find(|a| a.name() == name).map(|a| a.value())
}

fn is(node: &Node, name: &str) -> bool {
    node.tag_name().name() == name
}

// --- xlsx ---------------------------------------------------------------

/// Each sheet's name and the part that holds it, in the workbook's order.
fn sheet_targets(workbook: &str, rels: &str) -> Result<Vec<(String, String)>, String> {
    let rels_doc = parse(rels).ok();
    let target_of: HashMap<&str, &str> = rels_doc
        .as_ref()
        .map(|d| d.descendants().filter(|n| is(n, "Relationship")).filter_map(|n| Some((attr(n, "Id")?, attr(n, "Target")?))).collect())
        .unwrap_or_default();
    let doc = parse(workbook)?;
    let mut out = Vec::new();
    for (index, sheet) in doc.descendants().filter(|n| is(n, "sheet")).enumerate() {
        let name = attr(sheet, "name").unwrap_or(tr!("Sheet", "Planilha")).to_string();
        let target = attr(sheet, "id").and_then(|id| target_of.get(id).copied());
        let path = match target {
            Some(t) if t.starts_with('/') => t.trim_start_matches('/').to_string(),
            Some(t) => format!("xl/{t}"),
            None => format!("xl/worksheets/sheet{}.xml", index + 1),
        };
        out.push((name, path));
    }
    Ok(out)
}

/// The workbook's shared strings, rich text flattened, phonetic hints left out.
fn shared_strings(xml: &str) -> Vec<String> {
    let Ok(doc) = parse(xml) else { return Vec::new() };
    doc.root_element()
        .children()
        .filter(|n| is(n, "si"))
        .map(|si| {
            si.descendants()
                .filter(|n| is(n, "t") && !n.ancestors().any(|a| is(&a, "rPh")))
                .filter_map(|t| t.text())
                .collect()
        })
        .collect()
}

/// Which cell styles (`s="…"`) show a date, and whether with the time.
fn date_styles(xml: &str) -> HashMap<usize, bool> {
    let Ok(doc) = parse(xml) else { return HashMap::new() };
    let custom: HashMap<u32, String> = doc
        .descendants()
        .filter(|n| is(n, "numFmt"))
        .filter_map(|n| Some((attr(n, "numFmtId")?.parse().ok()?, attr(n, "formatCode")?.to_string())))
        .collect();
    let Some(xfs) = doc.descendants().find(|n| is(n, "cellXfs")) else { return HashMap::new() };
    let mut dates = HashMap::new();
    for (index, xf) in xfs.children().filter(|n| is(n, "xf")).enumerate() {
        let id: u32 = attr(xf, "numFmtId").and_then(|v| v.parse().ok()).unwrap_or(0);
        let kind = match id {
            14..=17 => Some(false),
            18..=22 | 45..=47 => Some(true),
            _ => custom.get(&id).and_then(|code| format_kind(code)),
        };
        if let Some(with_time) = kind {
            dates.insert(index, with_time);
        }
    }
    dates
}

/// A custom format's kind: `Some(with_time)` for dates, `None` otherwise.
fn format_kind(code: &str) -> Option<bool> {
    // Quoted text and `[…]` (colours, locales) say nothing about the kind.
    let mut plain = String::new();
    let mut quoted = false;
    let mut bracket = false;
    for c in code.chars() {
        match c {
            '"' => quoted = !quoted,
            '[' if !quoted => bracket = true,
            ']' if !quoted => bracket = false,
            _ if !quoted && !bracket => plain.push(c.to_ascii_lowercase()),
            _ => {}
        }
    }
    let date = plain.contains('d') || plain.contains('y');
    let time = plain.contains('h') || plain.contains('s');
    (date || time).then_some(time)
}

/// "B12" → column 1 (zero-based); Excel never goes past three letters (XFD).
fn column(reference: &str) -> Option<usize> {
    let letters: String = reference.chars().take_while(char::is_ascii_alphabetic).collect();
    if letters.is_empty() || letters.len() > 3 {
        return None;
    }
    Some(letters.bytes().fold(0usize, |n, b| n * 26 + usize::from(b.to_ascii_uppercase() - b'A' + 1)) - 1)
}

fn xlsx_rows(xml: &str, strings: &[String], dates: &HashMap<usize, bool>, budget: &mut usize) -> Result<Vec<Vec<String>>, String> {
    let doc = parse(xml)?;
    let Some(data) = doc.descendants().find(|n| is(n, "sheetData")) else { return Ok(Vec::new()) };
    let mut rows: Vec<Vec<String>> = Vec::new();
    for row in data.children().filter(|n| is(n, "row")) {
        let index = attr(row, "r").and_then(|r| r.parse::<usize>().ok()).map_or(rows.len(), |r| r.saturating_sub(1));
        if index >= MAX_ROWS {
            break;
        }
        // Blank rows Excel left out still count.
        while rows.len() < index {
            rows.push(Vec::new());
        }
        let mut cells: Vec<String> = Vec::new();
        for cell in row.children().filter(|n| is(n, "c")) {
            let col = attr(cell, "r").and_then(column).unwrap_or(cells.len());
            if col >= MAX_COLS || *budget == 0 {
                continue;
            }
            *budget -= 1;
            let value = cell.children().find(|n| is(n, "v")).and_then(|v| v.text()).unwrap_or("");
            let text = match attr(cell, "t") {
                Some("s") => value.parse::<usize>().ok().and_then(|i| strings.get(i).cloned()).unwrap_or_default(),
                Some("inlineStr") => cell.descendants().filter(|n| is(n, "t")).filter_map(|t| t.text()).collect(),
                Some("b") => (if value == "1" { tr!("TRUE", "VERDADEIRO") } else { tr!("FALSE", "FALSO") }).to_string(),
                Some("str" | "e") => value.to_string(),
                _ => {
                    let style = attr(cell, "s").and_then(|s| s.parse::<usize>().ok());
                    match (value.parse::<f64>(), style.and_then(|s| dates.get(&s))) {
                        (Ok(serial), Some(&with_time)) => excel_date(serial, with_time).unwrap_or_else(|| number(serial)),
                        (Ok(n), None) => number(n),
                        (Err(_), _) => value.to_string(),
                    }
                }
            };
            if cells.len() <= col {
                cells.resize(col + 1, String::new());
            }
            cells[col] = clip(text);
        }
        if rows.len() == index {
            rows.push(cells);
        } else {
            rows[index] = cells;
        }
    }
    Ok(rows)
}

/// A number as a sheet shows it: no float noise.
fn number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        return format!("{}", n as i64);
    }
    let text = format!("{:.10}", n);
    let text = text.trim_end_matches('0').trim_end_matches('.');
    qk_core::lang::decimal(text.to_string())
}

/// An Excel serial (days since 1899-12-30) as a date.
fn excel_date(serial: f64, with_time: bool) -> Option<String> {
    // A CNPJ typed into a date column is no date.
    if !(0.0..=MAX_SERIAL).contains(&serial) {
        return None;
    }
    let base = chrono::NaiveDate::from_ymd_opt(1899, 12, 30)?.and_hms_opt(0, 0, 0)?;
    let seconds = (serial * 86_400.0).round() as i64;
    let at = base.checked_add_signed(chrono::Duration::seconds(seconds))?;
    Some(if serial < 1.0 {
        at.format("%H:%M").to_string()
    } else if with_time {
        at.format(tr!("%Y-%m-%d %H:%M", "%d/%m/%Y %H:%M")).to_string()
    } else {
        at.format(tr!("%Y-%m-%d", "%d/%m/%Y")).to_string()
    })
}

// --- ods ----------------------------------------------------------------

/// Each sheet's name and rows; the text of a cell is what the sheet shows.
fn ods(xml: &str, budget: &mut usize) -> Result<Vec<Sheet>, String> {
    let doc = parse(xml)?;
    let mut sheets = Vec::new();
    for table in doc.descendants().filter(|n| is(n, "table") && n.parent().is_some_and(|p| is(&p, "spreadsheet"))).take(MAX_SHEETS) {
        let name = attr(table, "name").unwrap_or(tr!("Sheet", "Planilha")).to_string();
        let mut rows: Vec<Vec<String>> = Vec::new();
        for row in table.descendants().filter(|n| is(n, "table-row")) {
            if rows.len() >= MAX_ROWS {
                break;
            }
            let mut cells = Vec::new();
            for cell in row.children().filter(|n| is(n, "table-cell") || is(n, "covered-table-cell")) {
                let text = clip(
                    cell.children()
                        .filter(|n| is(n, "p"))
                        .map(|p| p.descendants().filter(|n| n.is_text()).filter_map(|n| n.text()).collect::<String>())
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                // Repeats pad a sheet out to a million cells: a preview stops at its limits.
                let repeat: usize = attr(cell, "number-columns-repeated").and_then(|r| r.parse().ok()).unwrap_or(1);
                for _ in 0..repeat.min(MAX_COLS) {
                    if cells.len() >= MAX_COLS || *budget == 0 {
                        break;
                    }
                    *budget -= 1;
                    cells.push(text.clone());
                }
            }
            let repeat: usize = attr(row, "number-rows-repeated").and_then(|r| r.parse().ok()).unwrap_or(1);
            // Repeated blank rows only pad the sheet out: one stands for all.
            let blank = cells.iter().all(String::is_empty);
            for _ in 0..repeat.min(MAX_ROWS - rows.len()) {
                if !blank && *budget < cells.len() {
                    break;
                }
                if !blank {
                    *budget -= cells.len();
                }
                rows.push(if blank { Vec::new() } else { cells.clone() });
            }
        }
        sheets.push((name, rows));
    }
    Ok(sheets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xlsx_cells_land_in_their_columns() {
        let strings = vec!["Name".to_string(), "Ana".to_string()];
        let dates = HashMap::from([(1, false)]);
        let xml = r#"<worksheet><sheetData>
            <row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1" t="inlineStr"><is><t>Total</t></is></c></row>
            <row r="3"><c r="A3" t="s"><v>1</v></c><c r="B3" s="1"><v>45951</v></c><c r="C3"><v>1234.5</v></c><c r="D3" t="b"><v>1</v></c></row>
            </sheetData></worksheet>"#;
        let rows = xlsx_rows(xml, &strings, &dates, &mut MAX_CELLS.clone()).unwrap();
        assert_eq!(rows[0], ["Name", "", "Total"]);
        assert!(rows[1].is_empty());
        assert_eq!(rows[2], ["Ana", "2025-10-21", "1234.5", "TRUE"]);
    }

    #[test]
    fn numbers_and_formats_read_like_a_sheet() {
        assert_eq!(number(3.0), "3");
        assert_eq!(number(0.1 + 0.2), "0.3");
        assert_eq!(number(-2.25), "-2.25");
        assert_eq!(format_kind("dd/mm/yyyy"), Some(false));
        assert_eq!(format_kind("[$-416]d mmm yy h:mm"), Some(true));
        assert_eq!(format_kind(r#"#,##0.00 "dias""#), None);
        assert_eq!(format_kind("[Red]0.00"), None);
        assert_eq!(column("AA10"), Some(26));
        assert_eq!(column("ABCDEFGHIJKLMNOPQ1"), None);
        // A CNPJ in a date column stays a number instead of stopping the worker.
        assert_eq!(excel_date(12_345_678_000_190.0, false), None);
        assert_eq!(excel_date(-1.0, false), None);
        assert_eq!(clip("a".repeat(1500)).chars().count(), MAX_CELL_CHARS + 1);
    }

    #[test]
    fn workbook_names_its_sheets_in_order() {
        let workbook = r#"<workbook xmlns:r="r"><sheets><sheet name="Vendas" r:id="rId2"/><sheet name="Custos" r:id="rId1"/></sheets></workbook>"#;
        let rels = r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet2.xml"/><Relationship Id="rId2" Target="/xl/worksheets/sheet1.xml"/></Relationships>"#;
        assert_eq!(
            sheet_targets(workbook, rels).unwrap(),
            [("Vendas".to_string(), "xl/worksheets/sheet1.xml".to_string()), ("Custos".to_string(), "xl/worksheets/sheet2.xml".to_string())]
        );
    }

    #[test]
    fn ods_repeats_stay_small() {
        let xml = r#"<d xmlns:t="t" xmlns:x="x"><x:spreadsheet><t:table t:name="Folha1">
            <t:table-row><t:table-cell><x:p>a</x:p></t:table-cell><t:table-cell t:number-columns-repeated="3"><x:p>b</x:p></t:table-cell><t:table-cell t:number-columns-repeated="16000"/></t:table-row>
            <t:table-row t:number-rows-repeated="1048570"><t:table-cell t:number-columns-repeated="1024"/></t:table-row>
            </t:table></x:spreadsheet></d>"#;
        let mut budget = MAX_CELLS;
        let sheets = ods(xml, &mut budget).unwrap();
        assert_eq!(sheets[0].0, "Folha1");
        assert_eq!(sheets[0].1[0][..4], ["a", "b", "b", "b"]);
        assert_eq!(sheets[0].1.len(), MAX_ROWS);
        assert!(sheets[0].1.iter().all(|row| row.len() <= MAX_COLS));
        assert!(sheets[0].1[1].is_empty());
    }
}
