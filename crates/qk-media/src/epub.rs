//! An epub's cover, title and author: its container points at the package
//! (OPF), which names them.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

/// Parts of a book read whole; a cover or a package past this is refused.
const MAX_PART: u64 = 32 * 1024 * 1024;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Book {
    pub title: Option<String>,
    pub author: Option<String>,
    /// The cover picture's bytes, as stored.
    pub cover: Option<Vec<u8>>,
}

pub fn read(path: &Path) -> Result<Book, String> {
    let mut zip = ::zip::ZipArchive::new(BufReader::new(File::open(path).map_err(|e| e.to_string())?))
        .map_err(|e| e.to_string())?;
    let container = part(&mut zip, "META-INF/container.xml")?;
    let opf_path = rootfile(&container).ok_or(tr!("no OPF package", "sem pacote OPF"))?;
    let opf = part(&mut zip, &opf_path)?;
    let package = package(&opf)?;
    let base = opf_path.rsplit_once('/').map(|(dir, _)| format!("{dir}/")).unwrap_or_default();
    let cover = package.cover_href.and_then(|href| part_bytes(&mut zip, &join(&base, &href)).ok());
    Ok(Book { title: package.title, author: package.author, cover })
}

pub fn part_bytes<R: Read + std::io::Seek>(zip: &mut ::zip::ZipArchive<R>, name: &str) -> Result<Vec<u8>, String> {
    let file = zip.by_name(name).map_err(|_| trf!("{name} is missing", "falta {name}"))?;
    if file.size() > MAX_PART {
        return Err(trf!("{name} is too large", "{name} grande demais"));
    }
    let mut bytes = Vec::with_capacity((file.size() as usize).min(1024 * 1024));
    file.take(MAX_PART + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_PART {
        return Err(trf!("{name} is too large", "{name} grande demais"));
    }
    Ok(bytes)
}

pub fn part<R: Read + std::io::Seek>(zip: &mut ::zip::ZipArchive<R>, name: &str) -> Result<String, String> {
    part_bytes(zip, name).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// `a/b/` + `../img/c.jpg` = `a/img/c.jpg`, inside the book only.
fn join(base: &str, href: &str) -> String {
    let href = href.split('#').next().unwrap_or(href);
    let mut parts: Vec<String> = if href.starts_with('/') {
        Vec::new()
    } else {
        base.split('/').filter(|p| !p.is_empty()).map(str::to_string).collect()
    };
    for piece in href.split('/') {
        match piece {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(percent_decode(p)),
        }
    }
    parts.join("/")
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Maximum XML nesting depth allowed before calling `roxmltree` (recursive tokenizer).
pub const MAX_XML_DEPTH: usize = 256;

/// How deep the elements of `xml` nest, read without parsing it: comments,
/// CDATA, processing instructions, declarations and quoted attribute values are stepped over.
pub fn xml_depth(xml: &str) -> usize {
    let bytes = xml.as_bytes();
    let (mut depth, mut deepest, mut i) = (0usize, 0usize, 0usize);
    let skip_to = |from: usize, end: &[u8]| -> usize {
        bytes[from..].windows(end.len()).position(|w| w == end).map_or(bytes.len(), |at| from + at + end.len())
    };
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &bytes[i..];
        if rest.starts_with(b"<!--") {
            i = skip_to(i + 4, b"-->");
        } else if rest.starts_with(b"<![CDATA[") {
            i = skip_to(i + 9, b"]]>");
        } else if rest.starts_with(b"<?") {
            i = skip_to(i + 2, b"?>");
        } else if rest.starts_with(b"<!") {
            i = skip_to(i + 2, b">");
        } else if rest.starts_with(b"</") {
            depth = depth.saturating_sub(1);
            i = skip_to(i + 2, b">");
        } else {
            let mut j = i + 1;
            let mut quote = None;
            while j < bytes.len() {
                match (quote, bytes[j]) {
                    (None, b'"' | b'\'') => quote = Some(bytes[j]),
                    (Some(q), c) if c == q => quote = None,
                    (None, b'>') => break,
                    _ => {}
                }
                j += 1;
            }
            if j == 0 || bytes.get(j - 1) != Some(&b'/') {
                depth += 1;
                deepest = deepest.max(depth);
            }
            i = j + 1;
        }
    }
    deepest
}

fn rootfile(container: &str) -> Option<String> {
    if xml_depth(container) > MAX_XML_DEPTH {
        return None;
    }
    let doc = roxmltree::Document::parse(container).ok()?;
    doc.descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .map(str::to_string)
}

struct Package {
    title: Option<String>,
    author: Option<String>,
    cover_href: Option<String>,
}

fn package(opf: &str) -> Result<Package, String> {
    if xml_depth(opf) > MAX_XML_DEPTH {
        return Err(tr!("XML nested too deeply", "XML aninhado demais").into());
    }
    let doc = roxmltree::Document::parse(opf).map_err(|e| e.to_string())?;
    let text = |name: &str| {
        doc.descendants()
            .find(|n| n.tag_name().name() == name && n.tag_name().namespace().is_some_and(|ns| ns.contains("purl.org/dc")))
            .and_then(|n| n.text())
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    };
    let items: Vec<roxmltree::Node> = doc.descendants().filter(|n| n.tag_name().name() == "item").collect();
    // EPUB 3 marks the cover; EPUB 2 names its id in a <meta name="cover">.
    let by_property = items.iter().find(|n| n.attribute("properties").is_some_and(|p| p.split_whitespace().any(|p| p == "cover-image")));
    let cover_id = doc
        .descendants()
        .find(|n| n.tag_name().name() == "meta" && n.attribute("name") == Some("cover"))
        .and_then(|n| n.attribute("content"));
    let by_id = cover_id.and_then(|id| items.iter().find(|n| n.attribute("id") == Some(id)));
    let cover_href = by_property.or(by_id).and_then(|n| n.attribute("href")).map(str::to_string);
    Ok(Package { title: text("title"), author: text("creator"), cover_href })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_book(path: &Path, opf: &str) {
        let mut zip = ::zip::ZipWriter::new(File::create(path).unwrap());
        let options = ::zip::write::SimpleFileOptions::default();
        zip.start_file("mimetype", options).unwrap();
        zip.write_all(b"application/epub+zip").unwrap();
        zip.start_file("META-INF/container.xml", options).unwrap();
        zip.write_all(br#"<?xml version="1.0"?><container xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
        zip.start_file("OEBPS/content.opf", options).unwrap();
        zip.write_all(opf.as_bytes()).unwrap();
        zip.start_file("OEBPS/img/capa 1.png", options).unwrap();
        zip.write_all(b"PNGDATA").unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn reads_title_author_and_cover() {
        let dir = std::env::temp_dir().join(format!("quack-epub-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("livro.epub");
        let opf = r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title> Dom Casmurro </dc:title><dc:creator>Machado de Assis</dc:creator><meta name="cover" content="c"/></metadata><manifest><item id="c" href="img/capa%201.png" media-type="image/png"/></manifest></package>"#;
        write_book(&path, opf);
        let book = read(&path).unwrap();
        assert_eq!(book.title.as_deref(), Some("Dom Casmurro"));
        assert_eq!(book.author.as_deref(), Some("Machado de Assis"));
        assert_eq!(book.cover.as_deref(), Some(&b"PNGDATA"[..]));

        let three = opf.replace(r#"<meta name="cover" content="c"/>"#, "").replace(r#"id="c""#, r#"id="x" properties="cover-image""#);
        write_book(&path, &three);
        assert!(read(&path).unwrap().cover.is_some());
        assert_eq!(join("OEBPS/text/", "../img/a.jpg#f"), "OEBPS/img/a.jpg");
        std::fs::write(&path, b"nada").unwrap();
        assert!(read(&path).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn xml_depth_handles_pi_and_rejects_deep_nesting() {
        assert_eq!(xml_depth(r#"<?pi a=">"?><root><child/></root>"#), 1);
        assert_eq!(xml_depth(r#"<?pi a=">"?><root><child></child></root>"#), 2);
        let deep = format!("{}x{}", "<a>".repeat(MAX_XML_DEPTH + 10), "</a>".repeat(MAX_XML_DEPTH + 10));
        assert!(xml_depth(&deep) > MAX_XML_DEPTH);
        assert!(package(&deep).is_err());
        assert!(rootfile(&deep).is_none());
    }
}
