//! Pure-Rust tonal syntax highlighter for Quick Look.
//!
//! Returns semantic [`Tone`] spans only; the UI maps tones to monochrome
//! `Palette` shades (no hue outside the tag dots).

use std::path::Path;

/// Visual emphasis class of a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Keyword,
    Type,
    String,
    Number,
    Comment,
    Punct,
}

/// One byte range inside the highlighted line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub tone: Tone,
}

/// Language grammar picked from a file's extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Rust,
    Python,
    JsTs,
    Go,
    C,
    Shell,
    Json,
    Toml,
    Yaml,
    Markdown,
    HtmlCss,
    Sql,
    Plain,
}

impl Lang {
    pub fn for_path(path: &Path) -> Self {
        let ext = path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase());
        match ext.as_deref() {
            Some("rs") => Self::Rust,
            Some("py" | "pyi") => Self::Python,
            Some("js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "mts") => Self::JsTs,
            Some("go") => Self::Go,
            Some("c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh") => Self::C,
            Some("sh" | "bash" | "zsh" | "fish") => Self::Shell,
            Some("json" | "jsonc") => Self::Json,
            Some("toml") => Self::Toml,
            Some("yaml" | "yml") => Self::Yaml,
            Some("md" | "markdown" | "mdx") => Self::Markdown,
            Some("html" | "htm" | "xml" | "svg" | "css" | "scss" | "sass") => Self::HtmlCss,
            Some("sql") => Self::Sql,
            _ => Self::Plain,
        }
    }

    fn line_comment(self) -> Option<&'static str> {
        match self {
            Self::Rust | Self::JsTs | Self::Go | Self::C | Self::Json => Some("//"),
            Self::Python | Self::Shell | Self::Toml | Self::Yaml => Some("#"),
            Self::Sql => Some("--"),
            Self::Markdown | Self::HtmlCss | Self::Plain => None,
        }
    }

    fn keywords(self) -> &'static [&'static str] {
        match self {
            Self::Rust => &[
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
                "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop",
                "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static",
                "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while",
            ],
            Self::Python => &[
                "and", "as", "assert", "async", "await", "break", "class", "continue", "def",
                "del", "elif", "else", "except", "False", "finally", "for", "from", "global",
                "if", "import", "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass",
                "raise", "return", "True", "try", "while", "with", "yield",
            ],
            Self::JsTs => &[
                "as", "async", "await", "break", "case", "catch", "class", "const", "continue",
                "default", "delete", "do", "else", "enum", "export", "extends", "false", "finally",
                "for", "from", "function", "if", "implements", "import", "in", "instanceof",
                "interface", "let", "new", "null", "of", "return", "static", "super", "switch",
                "this", "throw", "true", "try", "type", "typeof", "undefined", "var", "void",
                "while", "yield",
            ],
            Self::Go => &[
                "break", "case", "chan", "const", "continue", "default", "defer", "else",
                "fallthrough", "false", "for", "func", "go", "goto", "if", "import", "interface",
                "map", "nil", "package", "range", "return", "select", "struct", "switch", "true",
                "type", "var",
            ],
            Self::C => &[
                "auto", "bool", "break", "case", "char", "class", "const", "constexpr", "continue",
                "default", "do", "double", "else", "enum", "extern", "false", "float", "for",
                "goto", "if", "inline", "int", "long", "namespace", "new", "nullptr", "NULL",
                "private", "public", "return", "short", "signed", "sizeof", "static", "struct",
                "switch", "template", "this", "true", "typedef", "typename", "union", "unsigned",
                "using", "virtual", "void", "volatile", "while",
            ],
            Self::Shell => &[
                "case", "do", "done", "elif", "else", "esac", "export", "false", "fi", "for",
                "function", "if", "in", "local", "readonly", "return", "set", "then", "true",
                "unset", "while",
            ],
            Self::Json | Self::Toml | Self::Yaml => &["true", "false", "null", "True", "False", "None"],
            Self::Sql => &[
                "select", "from", "where", "and", "or", "not", "insert", "into", "values",
                "update", "set", "delete", "create", "table", "drop", "alter", "join", "left",
                "right", "inner", "outer", "on", "as", "group", "by", "order", "limit", "offset",
                "null", "is", "in", "distinct", "having", "union", "begin", "commit", "rollback",
                "SELECT", "FROM", "WHERE", "AND", "OR", "NOT", "INSERT", "INTO", "VALUES",
                "UPDATE", "SET", "DELETE", "CREATE", "TABLE", "DROP", "ALTER", "JOIN", "LEFT",
                "RIGHT", "INNER", "OUTER", "ON", "AS", "GROUP", "BY", "ORDER", "LIMIT", "OFFSET",
                "NULL", "IS", "IN", "DISTINCT", "HAVING", "UNION", "BEGIN", "COMMIT", "ROLLBACK",
            ],
            Self::HtmlCss => &[
                "display", "position", "margin", "padding", "color", "background", "border",
                "font", "width", "height", "flex", "grid", "important",
            ],
            Self::Markdown | Self::Plain => &[],
        }
    }
}

/// Highlight a single line into contiguous, non-overlapping UTF-8-safe spans.
pub fn highlight_line(lang: Lang, line: &str) -> Vec<Span> {
    if line.is_empty() {
        return Vec::new();
    }
    if lang == Lang::Markdown {
        return highlight_markdown(line);
    }
    if lang == Lang::Plain {
        return vec![Span { start: 0, end: line.len(), tone: Tone::Plain }];
    }

    let bytes = line.as_bytes();
    let comment = lang.line_comment();
    let keywords = lang.keywords();
    let mut out = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let rest = &line[i..];

        // Line comment runs to end of line.
        if let Some(prefix) = comment {
            if rest.starts_with(prefix) {
                push_span(&mut out, i, line.len(), Tone::Comment);
                break;
            }
        }
        // HTML/XML comment.
        if lang == Lang::HtmlCss && rest.starts_with("<!--") {
            let end = rest.get(4..).and_then(|after| after.find("-->")).map_or(line.len(), |pos| i + 4 + pos + 3);
            push_span(&mut out, i, end, Tone::Comment);
            i = end;
            continue;
        }
        // C/Rust/JS/Go/CSS block comment (single-line slice).
        if matches!(lang, Lang::Rust | Lang::JsTs | Lang::Go | Lang::C | Lang::HtmlCss) && rest.starts_with("/*") {
            let end = rest.get(2..).and_then(|after| after.find("*/")).map_or(line.len(), |pos| i + 2 + pos + 2);
            push_span(&mut out, i, end, Tone::Comment);
            i = end;
            continue;
        }
        // Strings (`"`, `'`, `` ` ``).
        let b = bytes[i];
        if b == b'"' || b == b'`' || (b == b'\'' && !is_rust_lifetime(lang, bytes, i)) {
            let end = scan_string(bytes, i, b);
            push_span(&mut out, i, end, Tone::String);
            i = end;
            continue;
        }
        // Numbers (leading digit, optionally hex/bin/oct/float suffix).
        if b.is_ascii_digit() {
            let mut j = i + 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'.')
            {
                j += 1;
            }
            push_span(&mut out, i, j, Tone::Number);
            i = j;
            continue;
        }
        // Identifiers / keywords / types.
        if b.is_ascii_alphabetic() || b == b'_' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            let word = &line[i..j];
            let tone = if keywords.contains(&word) {
                Tone::Keyword
            } else if matches!(lang, Lang::Rust | Lang::Go | Lang::JsTs | Lang::Python | Lang::C)
                && word.as_bytes()[0].is_ascii_uppercase()
                && word.len() > 1
            {
                Tone::Type
            } else {
                Tone::Plain
            };
            push_span(&mut out, i, j, tone);
            i = j;
            continue;
        }
        // Punctuation.
        if b.is_ascii_punctuation() {
            push_span(&mut out, i, i + 1, Tone::Punct);
            i += 1;
            continue;
        }
        // Whitespace or UTF-8 multibyte character: advance one full char.
        let step = rest.chars().next().map_or(1, char::len_utf8);
        push_span(&mut out, i, i + step, Tone::Plain);
        i += step;
    }

    out
}

fn is_rust_lifetime(lang: Lang, bytes: &[u8], i: usize) -> bool {
    if lang != Lang::Rust {
        return false;
    }
    // Heuristic: `'a` without a closing quote two bytes later is a lifetime.
    bytes.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && bytes.get(i + 2).is_none_or(|c| *c != b'\'')
        && bytes.get(i + 1).is_some_and(|c| *c != b'\\')
}

fn scan_string(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn highlight_markdown(line: &str) -> Vec<Span> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return vec![Span { start: 0, end: line.len(), tone: Tone::Keyword }];
    }
    if trimmed.starts_with('>') || trimmed.starts_with("<!--") {
        return vec![Span { start: 0, end: line.len(), tone: Tone::Comment }];
    }
    let mut out = Vec::new();
    let mut i = 0;
    let bytes = line.as_bytes();
    while i < bytes.len() {
        let rest = &line[i..];
        if let Some(after) = rest.strip_prefix("**") {
            if let Some(close) = after.find("**") {
                let end = i + 2 + close + 2;
                push_span(&mut out, i, end, Tone::Keyword);
                i = end;
                continue;
            }
        }
        if bytes[i] == b'`' {
            if let Some(close) = rest[1..].find('`') {
                let end = i + 1 + close + 1;
                push_span(&mut out, i, end, Tone::String);
                i = end;
                continue;
            }
        }
        let step = rest.chars().next().map_or(1, char::len_utf8);
        push_span(&mut out, i, i + step, Tone::Plain);
        i += step;
    }
    out
}

fn push_span(out: &mut Vec<Span>, start: usize, end: usize, tone: Tone) {
    if start >= end {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.tone == tone && last.end == start {
            last.end = end;
            return;
        }
    }
    out.push(Span { start, end, tone });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_rust_keywords_strings_numbers_and_comments() {
        let line = r#"let count = 42; // "nota""#;
        let spans = highlight_line(Lang::Rust, line);
        let text: String = spans.iter().map(|s| &line[s.start..s.end]).collect();
        assert_eq!(text, line);
        assert!(spans.iter().any(|s| &line[s.start..s.end] == "let" && s.tone == Tone::Keyword));
        assert!(spans.iter().any(|s| &line[s.start..s.end] == "42" && s.tone == Tone::Number));
        assert!(spans.iter().any(|s| &line[s.start..s.end] == r#"// "nota""# && s.tone == Tone::Comment));
    }

    #[test]
    fn handles_escaped_quotes_and_utf8() {
        let line = r#"msg = "olá \"mundo\""; # comentário café"#;
        let spans = highlight_line(Lang::Python, line);
        let text: String = spans.iter().map(|s| &line[s.start..s.end]).collect();
        assert_eq!(text, line);
        assert!(spans.iter().any(|s| &line[s.start..s.end] == r#""olá \"mundo\"""# && s.tone == Tone::String));
        assert!(spans.iter().any(|s| s.tone == Tone::Comment && line[s.start..s.end].contains("café")));
    }

    #[test]
    fn markdown_highlights_headings_bold_and_code() {
        assert_eq!(highlight_line(Lang::Markdown, "# Título")[0].tone, Tone::Keyword);
        let line = "texto **forte** e `código`";
        let spans = highlight_line(Lang::Markdown, line);
        assert!(spans.iter().any(|s| &line[s.start..s.end] == "**forte**" && s.tone == Tone::Keyword));
        assert!(spans.iter().any(|s| &line[s.start..s.end] == "`código`" && s.tone == Tone::String));
    }
}
