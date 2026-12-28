//! Structured search query parser (`ext:`, `kind:`, `size:`, `date:`, `tag:`, `-neg`).

use std::path::Path;
use std::time::{Duration, SystemTime};

use chrono::NaiveDate;

use crate::format::{AUDIO_EXTS, VIDEO_EXTS};

/// Semantic file kind accepted by `kind:` / `tipo:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QueryKind {
    Folders,
    Images,
    Videos,
    Audio,
    Documents,
    Archives,
    Code,
    Pdf,
}

impl QueryKind {
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Folders => &[],
            Self::Images => &[
                "png", "jpg", "jpeg", "gif", "webp", "avif", "heic", "bmp", "tif", "tiff", "svg",
                "ico", "raw", "cr2", "nef", "dng",
            ],
            Self::Videos => VIDEO_EXTS,
            Self::Audio => AUDIO_EXTS,
            Self::Documents => &[
                "pdf", "txt", "md", "doc", "docx", "odt", "rtf", "xls", "xlsx", "ods", "csv",
                "ppt", "pptx", "odp", "epub", "tex",
            ],
            Self::Archives => &["zip", "rar", "7z", "tar", "gz", "xz", "bz2", "zst", "tgz", "txz", "tzst", "iso"],
            Self::Code => &[
                "rs", "py", "js", "mjs", "cjs", "ts", "tsx", "jsx", "go", "c", "h", "cpp", "hpp",
                "cc", "java", "kt", "swift", "rb", "php", "lua", "sh", "bash", "zsh", "fish",
                "toml", "yaml", "yml", "json", "xml", "html", "css", "scss", "sql", "zig", "nix",
            ],
            Self::Pdf => &["pdf"],
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "folder" | "folders" | "dir" | "pasta" | "pastas" => Some(Self::Folders),
            "image" | "images" | "img" | "imagem" | "imagens" | "foto" | "fotos" => Some(Self::Images),
            "video" | "videos" | "vídeo" | "vídeos" => Some(Self::Videos),
            "audio" | "audios" | "áudio" | "áudios" | "musica" | "música" | "som" => Some(Self::Audio),
            "doc" | "docs" | "document" | "documents" | "documento" | "documentos" => Some(Self::Documents),
            "archive" | "archives" | "zip" | "compactado" | "compactados" => Some(Self::Archives),
            "code" | "codigo" | "código" | "src" => Some(Self::Code),
            "pdf" => Some(Self::Pdf),
            _ => {
                // Non-ASCII pt-BR aliases checked via lowercase UTF-8.
                match raw.to_lowercase().as_str() {
                    "vídeo" | "vídeos" => Some(Self::Videos),
                    "áudio" | "áudios" | "música" => Some(Self::Audio),
                    "código" => Some(Self::Code),
                    _ => None,
                }
            }
        }
    }
}

/// Inclusive byte size bounds from `size:` / `tamanho:`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SizeBound {
    pub min: Option<u64>,
    pub max: Option<u64>,
}

impl SizeBound {
    pub fn accepts(self, size: u64) -> bool {
        self.min.is_none_or(|min| size >= min) && self.max.is_none_or(|max| size <= max)
    }

    pub fn merged(self, other: Self) -> Self {
        Self {
            min: match (self.min, other.min) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            },
            max: match (self.max, other.max) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
        }
    }
}

/// Parsed representation of a raw search box query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedQuery {
    pub text: String,
    pub exts: Vec<String>,
    pub excluded_exts: Vec<String>,
    pub excluded_terms: Vec<String>,
    pub kind: Option<QueryKind>,
    pub size: Option<SizeBound>,
    pub since: Option<SystemTime>,
    pub tags: Vec<String>,
}

impl ParsedQuery {
    pub fn has_filters(&self) -> bool {
        !self.exts.is_empty()
            || !self.excluded_exts.is_empty()
            || !self.excluded_terms.is_empty()
            || self.kind.is_some()
            || self.size.is_some()
            || self.since.is_some()
            || !self.tags.is_empty()
    }

    /// Post-filter check for index hits and disk-walked entries.
    /// Tag matching is handled separately against index tag bits.
    pub fn matches(
        &self,
        name: &str,
        path: &Path,
        is_dir: bool,
        size: u64,
        mtime: Option<SystemTime>,
    ) -> bool {
        if !self.excluded_terms.is_empty() {
            let lower_name = name.to_lowercase();
            if self.excluded_terms.iter().any(|term| lower_name.contains(term)) {
                return false;
            }
        }
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase());
        if !self.exts.is_empty() {
            if is_dir {
                return false;
            }
            if !ext
                .as_deref()
                .is_some_and(|e| self.exts.iter().any(|want| want == e))
            {
                return false;
            }
        }
        if !self.excluded_exts.is_empty()
            && ext
                .as_deref()
                .is_some_and(|e| self.excluded_exts.iter().any(|ban| ban == e))
        {
            return false;
        }
        if let Some(kind) = self.kind {
            let ok = match kind {
                QueryKind::Folders => is_dir,
                other => {
                    !is_dir
                        && ext
                            .as_deref()
                            .is_some_and(|e| other.extensions().contains(&e))
                }
            };
            if !ok {
                return false;
            }
        }
        if let Some(bound) = self.size {
            if is_dir || !bound.accepts(size) {
                return false;
            }
        }
        if let Some(since) = self.since {
            if !mtime.is_some_and(|m| m >= since) {
                return false;
            }
        }
        true
    }
}

/// Parses a search string into plain text plus structured filters.
pub fn parse(raw: &str, now: SystemTime) -> ParsedQuery {
    let mut parsed = ParsedQuery::default();
    let mut text_parts = Vec::new();
    for token in split_tokens(raw) {
        if token.is_empty() || token == "-" {
            continue;
        }
        if let Some((key, value)) = token.split_once(':') {
            let key_l = key.to_lowercase();
            match key_l.as_str() {
                "ext" => {
                    push_exts(value, &mut parsed.exts);
                    continue;
                }
                "-ext" => {
                    push_exts(value, &mut parsed.excluded_exts);
                    continue;
                }
                "kind" | "tipo" => {
                    if let Some(kind) = QueryKind::parse(value) {
                        parsed.kind = Some(kind);
                        continue;
                    }
                }
                "size" | "tamanho" => {
                    if let Some(bound) = parse_size_bound(value) {
                        parsed.size = Some(match parsed.size {
                            Some(prev) => prev.merged(bound),
                            None => bound,
                        });
                        continue;
                    }
                }
                "date" | "data" => {
                    if let Some(since) = parse_date(value, now) {
                        parsed.since = Some(match parsed.since {
                            Some(prev) => prev.max(since),
                            None => since,
                        });
                        continue;
                    }
                }
                "tag" => {
                    let t = value.trim().to_lowercase();
                    if !t.is_empty() {
                        parsed.tags.push(t);
                        continue;
                    }
                }
                _ => {}
            }
        }
        if let Some(neg) = token.strip_prefix('-') {
            if !neg.is_empty() {
                parsed.excluded_terms.push(neg.to_lowercase());
                continue;
            }
        }
        text_parts.push(token);
    }
    parsed.text = text_parts.join(" ");
    parsed
}

fn split_tokens(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn push_exts(raw: &str, out: &mut Vec<String>) {
    for part in raw.split(',') {
        let ext = part.trim().trim_start_matches('.').to_ascii_lowercase();
        if !ext.is_empty() && !out.contains(&ext) {
            out.push(ext);
        }
    }
}

/// Parses byte quantities using 1000-based SI units (matching `format_size`).
fn parse_bytes(raw: &str) -> Option<u64> {
    let s = raw.trim().to_ascii_lowercase();
    let num_end = s
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != ',')
        .unwrap_or(s.len());
    let num_str = s[..num_end].replace(',', ".");
    if num_str.is_empty() {
        return None;
    }
    let val: f64 = num_str.parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let mult = match s[num_end..].trim() {
        "" | "b" => 1.0,
        "k" | "kb" => 1_000.0,
        "m" | "mb" => 1_000_000.0,
        "g" | "gb" => 1_000_000_000.0,
        "t" | "tb" => 1_000_000_000_000.0,
        "kib" => 1024.0,
        "mib" => 1_048_576.0,
        "gib" => 1_073_741_824.0,
        _ => return None,
    };
    Some((val * mult) as u64)
}

fn parse_size_bound(raw: &str) -> Option<SizeBound> {
    let s = raw.trim();
    if let Some((a, b)) = s.split_once("..") {
        let min = (!a.is_empty()).then(|| parse_bytes(a)).flatten();
        let max = (!b.is_empty()).then(|| parse_bytes(b)).flatten();
        if (a.is_empty() || min.is_some()) && (b.is_empty() || max.is_some()) && (min.is_some() || max.is_some()) {
            return Some(SizeBound { min, max });
        }
        return None;
    }
    if let Some(rest) = s.strip_prefix(">=") {
        return Some(SizeBound { min: Some(parse_bytes(rest)?), max: None });
    }
    if let Some(rest) = s.strip_prefix('>') {
        let n = parse_bytes(rest)?;
        return Some(SizeBound { min: Some(n.saturating_add(1)), max: None });
    }
    if let Some(rest) = s.strip_prefix("<=") {
        return Some(SizeBound { min: None, max: Some(parse_bytes(rest)?) });
    }
    if let Some(rest) = s.strip_prefix('<') {
        let n = parse_bytes(rest)?;
        if n == 0 {
            return Some(SizeBound { min: Some(1), max: Some(0) });
        }
        return Some(SizeBound { min: None, max: Some(n - 1) });
    }
    let exact = parse_bytes(s)?;
    Some(SizeBound { min: Some(exact), max: Some(exact) })
}

fn parse_date(raw: &str, now: SystemTime) -> Option<SystemTime> {
    let s = raw.trim().to_lowercase();
    let secs = match s.as_str() {
        "today" | "hoje" => 86_400,
        "week" | "semana" => 7 * 86_400,
        "month" | "mes" | "mês" => 30 * 86_400,
        "year" | "ano" => 365 * 86_400,
        _ => {
            if let Some((strict, date_str)) = s
                .strip_prefix(">=")
                .map(|r| (false, r))
                .or_else(|| s.strip_prefix('>').map(|r| (true, r)))
                .or_else(|| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok().map(|_| (false, s.as_str())))
            {
                let mut d = NaiveDate::parse_from_str(date_str.trim(), "%Y-%m-%d").ok()?;
                if strict {
                    d = d.succ_opt()?;
                }
                let naive = d.and_hms_opt(0, 0, 0)?;
                let dt = naive.and_local_timezone(chrono::Local).earliest()?;
                let ts = dt.timestamp();
                return if ts >= 0 {
                    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(ts as u64))
                } else {
                    None
                };
            }
            if let Some(h) = s.strip_suffix('h') {
                h.parse::<u64>().ok()?.checked_mul(3600)?
            } else if let Some(d) = s.strip_suffix('d') {
                d.parse::<u64>().ok()?.checked_mul(86_400)?
            } else {
                let w = s.strip_suffix('w')?;
                w.parse::<u64>().ok()?.checked_mul(7 * 86_400)?
            }
        }
    };
    now.checked_sub(Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_structured_tokens_aliases_ranges_and_negations() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let q = parse(
            "relatorio ext:.PDF,png tipo:documento tamanho:1mb..50mb data:7d tag:Urgente -ext:tmp -rascunho",
            now,
        );
        assert_eq!(q.text, "relatorio");
        assert_eq!(q.exts, vec!["pdf", "png"]);
        assert_eq!(q.excluded_exts, vec!["tmp"]);
        assert_eq!(q.excluded_terms, vec!["rascunho"]);
        assert_eq!(q.kind, Some(QueryKind::Documents));
        assert_eq!(q.size, Some(SizeBound { min: Some(1_000_000), max: Some(50_000_000) }));
        assert_eq!(q.since, Some(now - Duration::from_secs(7 * 86_400)));
        assert_eq!(q.tags, vec!["urgente"]);
        assert!(q.has_filters());
    }

    #[test]
    fn matches_filters_accurately() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let q = parse("ext:pdf size:>10kb -rascunho", now);
        assert!(q.matches("final.pdf", Path::new("/docs/final.pdf"), false, 20_000, Some(now)));
        assert!(!q.matches("final.pdf", Path::new("/docs/final.pdf"), false, 5_000, Some(now)));
        assert!(!q.matches("rascunho.pdf", Path::new("/docs/rascunho.pdf"), false, 20_000, Some(now)));
        assert!(!q.matches("final.txt", Path::new("/docs/final.txt"), false, 20_000, Some(now)));
        assert!(!q.matches("pasta.pdf", Path::new("/docs/pasta.pdf"), true, 20_000, Some(now)));

        let code = parse("kind:código", now);
        assert!(code.matches("main.rs", Path::new("/src/main.rs"), false, 100, Some(now)));
        assert!(!code.matches("foto.png", Path::new("/src/foto.png"), false, 100, Some(now)));
    }

    #[test]
    fn plain_query_and_date_bounds_work() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let plain = parse("capa volume 08", now);
        assert_eq!(plain.text, "capa volume 08");
        assert!(!plain.has_filters());

        let dated = parse("date:>2026-01-01 data:24h", now);
        assert!(dated.since.is_some());
    }

    #[test]
    fn wave2_edge_cases_case_size_zero_dates_and_parent_prefix() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let ext_case = parse("EXT:PDF -EXT:TMP", now);
        assert_eq!(ext_case.exts, vec!["pdf"]);
        assert_eq!(ext_case.excluded_exts, vec!["tmp"]);

        let lt_zero = parse("size:<0", now);
        assert!(!lt_zero.matches("vazio.txt", Path::new("/tmp/vazio.txt"), false, 0, Some(now)));
        assert!(!lt_zero.matches("um.txt", Path::new("/tmp/um.txt"), false, 1, Some(now)));

        let strict_date = parse("date:>2026-01-01", now);
        let exact_date = parse("date:2026-01-01", now);
        let jan1_local = chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(chrono::Local)
            .earliest()
            .unwrap();
        let jan1_time = SystemTime::UNIX_EPOCH + Duration::from_secs(jan1_local.timestamp() as u64);
        assert!(!strict_date.matches("a.txt", Path::new("/a.txt"), false, 1, Some(jan1_time)));
        assert!(exact_date.matches("a.txt", Path::new("/a.txt"), false, 1, Some(jan1_time)));

        let neg = parse("-ana", now);
        assert!(neg.matches("relatorio.pdf", Path::new("/home/ana/docs/relatorio.pdf"), false, 10, Some(now)));
        assert!(!neg.matches("ana.pdf", Path::new("/home/ana/docs/ana.pdf"), false, 10, Some(now)));
    }
}
