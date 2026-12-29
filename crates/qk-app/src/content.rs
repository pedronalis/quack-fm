//! Search inside files, on demand: `rg` over text, and over PDFs through
//! this same binary as its preprocessor (`QUACK_RG_PRE=1`, which runs
//! `pdftotext` and marks each line with its page). Nothing is indexed.
//!
//! One `rg` at a time, owned by a manager thread: a new query or a stop kills
//! it, and so does the end of the process (`PR_SET_PDEATHSIG`).

use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use qk_index::{IndexHit, SearchFilter};
use qk_ui::search_results::Snippet;

/// Files with a match, at most.
pub const LIMIT: usize = 200;
/// The page mark the preprocessor puts before each line of a PDF. Its digits
/// are private-use characters: a search for "12" must not find page 12.
const PAGE_START: char = '\u{1}';
const PAGE_END: char = '\u{2}';
const PAGE_DIGIT_0: u32 = 0xE000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContentQuery {
    pub text: String,
    pub roots: Vec<PathBuf>,
    pub filter: SearchFilter,
    pub tag_id: Option<String>,
    pub exclude: Vec<String>,
    pub regex: bool,
    pub case_sensitive: bool,
    /// Matches per file (`-m`); defaults to `3` when `None`.
    pub max_matches: Option<u32>,
}

pub struct ContentDone {
    pub query: ContentQuery,
    /// Everything found so far, in the order `rg` met it.
    pub hits: Vec<(IndexHit, Snippet)>,
    /// `rg` finished (or the limit was reached).
    pub done: bool,
    /// Stopped at [`LIMIT`]: there may be more.
    pub capped: bool,
    pub missing_rg: bool,
    pub elapsed_ms: u64,
}

enum Order {
    Search(ContentQuery),
    Stop,
}

pub struct ContentSearcher {
    tx: Sender<Order>,
    rx: Receiver<ContentDone>,
}

impl ContentSearcher {
    /// `pre` is the program `rg` runs on each PDF (this binary).
    pub fn new(ctx: egui::Context, pre: PathBuf) -> Self {
        let (tx, orders) = mpsc::channel::<Order>();
        let (done_tx, rx) = mpsc::channel::<ContentDone>();
        thread::spawn(move || manage(orders, done_tx, ctx, pre));
        Self { tx, rx }
    }

    pub fn search(&self, query: ContentQuery) {
        let _ = self.tx.send(Order::Search(query));
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Order::Stop);
    }

    pub fn drain(&self) -> Vec<ContentDone> {
        self.rx.try_iter().collect()
    }
}

/// Owns the one running `rg`: kills it for the next query, a stop, or when
/// the app drops the searcher; reaps it when it ends by itself.
fn manage(orders: Receiver<Order>, done: Sender<ContentDone>, ctx: egui::Context, pre: PathBuf) {
    let mut current: Option<Child> = None;
    // The search a reader answers for; a reader of an older one stops quiet.
    let generation = Arc::new(AtomicU64::new(0));
    let finish = |child: &mut Option<Child>| {
        if let Some(mut child) = child.take() {
            let pgid = child.id() as libc::pid_t;
            // SAFETY: spawned with `process_group(0)`, so `pgid` is this child's
            // own group and has not been reaped yet because `wait()` follows.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    };
    loop {
        let order = if current.is_some() {
            match orders.recv_timeout(Duration::from_millis(250)) {
                Ok(order) => order,
                Err(RecvTimeoutError::Timeout) => {
                    if current.as_mut().is_some_and(|c| c.try_wait().ok().flatten().is_some()) {
                        current = None;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match orders.recv() {
                Ok(order) => order,
                Err(_) => break,
            }
        };
        // Before the kill: the old reader, woken by its pipe closing, must
        // already be stale and send nothing.
        let this = generation.fetch_add(1, Ordering::SeqCst) + 1;
        finish(&mut current);
        let Order::Search(query) = order else { continue };
        // rg with no path would search its working folder.
        let spawned = if query.roots.is_empty() { Err(std::io::ErrorKind::NotFound.into()) } else { spawn_rg(&query, &pre) };
        match spawned {
            Ok(mut child) => {
                let stdout = child.stdout.take();
                current = Some(child);
                let (done, ctx, generation) = (done.clone(), ctx.clone(), generation.clone());
                if let Some(stdout) = stdout {
                    let current = move || generation.load(Ordering::SeqCst) == this;
                    thread::spawn(move || read_matches(BufReader::new(stdout), query, done, ctx, current));
                }
            }
            Err(err) => {
                // No rg: an empty answer rather than a search that never ends.
                let missing_rg = !query.roots.is_empty() && err.kind() == std::io::ErrorKind::NotFound;
                let _ = done.send(ContentDone {
                    query,
                    hits: Vec::new(),
                    done: true,
                    capped: false,
                    missing_rg,
                    elapsed_ms: 0,
                });
                ctx.request_repaint();
            }
        }
    }
    finish(&mut current);
}

/// The arguments: the text as typed, any case, first match per file, the
/// index's exclusions, remote mounts skipped, PDFs through `pre`.
pub fn rg_args(query: &ContentQuery, pre: &Path) -> Vec<OsString> {
    let table = std::fs::read("/proc/self/mounts").ok();
    rg_args_with(query, pre, table.as_deref())
}

fn rg_args_with(query: &ContentQuery, pre: &Path, mounts_table: Option<&[u8]>) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["--json".into()];
    if !query.case_sensitive {
        args.push("-i".into());
    }
    if !query.regex {
        args.push("-F".into());
    }
    args.push(format!("-m{}", query.max_matches.unwrap_or(3).max(1)).into());
    for extra in ["--max-filesize", "50M", "--no-ignore", "--max-columns", "2000"] {
        args.push(extra.into());
    }
    match mounts_table {
        Some(table) => {
            for point in qk_core::disks::remote_mounts_inside(table, &query.roots) {
                let rel = point.to_string_lossy();
                let rel = rel.strip_prefix('/').unwrap_or(&rel);
                if !rel.is_empty() {
                    args.push("-g".into());
                    args.push(format!("!{}", escape_glob(rel)).into());
                }
            }
        }
        None => args.push("--one-file-system".into()),
    }
    // Hidden folders (the trash, caches) are skipped by rg itself.
    for name in qk_index::EXCLUDED_NAMES {
        args.push("-g".into());
        args.push(format!("!{}", escape_glob(name)).into());
    }
    for suffix in qk_index::EXCLUDED_SUFFIXES {
        let escaped = escape_glob(suffix);
        args.push("-g".into());
        args.push(format!("!**/{escaped}").into());
        args.push("-g".into());
        args.push(format!("!**/{escaped}/**").into());
    }
    let home = std::env::var("HOME").ok();
    for raw in &query.exclude {
        let rule = raw.trim().trim_end_matches('/');
        if rule.is_empty() {
            continue;
        }
        if let Some(abs) = rule.strip_prefix('/').map(ToOwned::to_owned).or_else(|| {
            let rest = rule.strip_prefix("~/").or_else(|| (rule == "~").then_some(""))?;
            let h = home.as_deref()?;
            let joined = if rest.is_empty() { h.to_string() } else { format!("{h}/{rest}") };
            Some(joined.strip_prefix('/').unwrap_or(&joined).to_string())
        }) {
            if !abs.is_empty() {
                let escaped = escape_glob(&abs);
                args.push("-g".into());
                args.push(format!("!/{escaped}").into());
                args.push("-g".into());
                args.push(format!("!{escaped}/**").into());
            }
        } else if rule.contains('/') {
            let escaped = escape_glob(rule);
            args.push("-g".into());
            args.push(format!("!**/{escaped}").into());
            args.push("-g".into());
            args.push(format!("!**/{escaped}/**").into());
        } else {
            args.push("-g".into());
            args.push(format!("!{}", escape_glob(rule)).into());
        }
    }
    args.push("--pre".into());
    args.push(pre.as_os_str().to_os_string());
    args.push("--pre-glob".into());
    args.push("*.{pdf,PDF}".into());
    args.push("--".into());
    args.push(query.text.clone().into());
    args.extend(query.roots.iter().map(|root| root.as_os_str().to_os_string()));
    args
}

fn escape_glob(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[' | ']' | '{' | '}' | '!') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn spawn_rg(query: &ContentQuery, pre: &Path) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new("rg");
    // Root CWD makes `-g !<abs-without-leading-slash>` anchor at `/`.
    command
        .current_dir("/")
        .args(rg_args(query, pre))
        .env("QUACK_RG_PRE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    die_with_parent(&mut command);
    command.spawn()
}

/// The child gets SIGKILL when the thread that started it ends, so a closed
/// app never leaves an `rg` behind.
fn die_with_parent(command: &mut Command) {
    qk_core::procutil::die_with_parent(command);
}

fn read_matches(
    reader: impl BufRead,
    query: ContentQuery,
    done: Sender<ContentDone>,
    ctx: egui::Context,
    current: impl Fn() -> bool,
) {
    let started = Instant::now();
    let mut hits: Vec<(IndexHit, Snippet)> = Vec::new();
    let mut seen: std::collections::HashMap<PathBuf, usize> = std::collections::HashMap::new();
    let mut sent = Instant::now();
    let send = |hits: &Vec<(IndexHit, Snippet)>, finished: bool| {
        if !current() {
            return false;
        }
        let answer = ContentDone {
            query: query.clone(),
            hits: hits.clone(),
            done: finished,
            capped: hits.len() >= LIMIT,
            missing_rg: false,
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
        let ok = done.send(answer).is_ok();
        ctx.request_repaint();
        ok
    };
    for line in reader.lines() {
        let Ok(line) = line else { break };
        if !current() {
            return;
        }
        let Some((path, snippet)) = parse_match(&line, &query.text) else { continue };
        if let Some(&idx) = seen.get(&path) {
            if let Some((_, existing)) = hits.get_mut(idx) {
                if !snippet.text.is_empty() && existing.text.len() < 180 {
                    existing.text.push_str("  ·  ");
                    existing.text.push_str(&snippet.text);
                }
            }
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        let kind = if meta.is_dir() { qk_core::EntryKind::Dir } else { qk_core::EntryKind::File };
        let mtime = meta.modified().ok();
        let tag_mask = query.filter.tag_bit.zip(query.tag_id.as_deref()).map(|(bit, id)| {
            if bit < 63 && qk_core::tags::read(&path).iter().any(|t| t == id) {
                1u64 << bit
            } else {
                0
            }
        });
        if !query.filter.accepts_with_tags(&path, kind, meta.len(), mtime, tag_mask) {
            continue;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        seen.insert(path.clone(), hits.len());
        hits.push((IndexHit { path, name, kind, size: meta.len(), mtime }, snippet));
        if hits.len() >= LIMIT {
            break;
        }
        if sent.elapsed() > Duration::from_millis(120) {
            if !send(&hits, false) {
                return;
            }
            sent = Instant::now();
        }
    }
    // Dropping the reader closes the pipe: an `rg` past the limit stops.
    send(&hits, true);
}

/// A `match` line of `rg --json`: the file and the line around the match.
pub fn parse_match(line: &str, query: &str) -> Option<(PathBuf, Snippet)> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    if value.get("type")?.as_str()? != "match" {
        return None;
    }
    let data = value.get("data")?;
    let path = data.get("path")?;
    let path = match (path.get("text").and_then(|t| t.as_str()), path.get("bytes").and_then(|b| b.as_str())) {
        (Some(text), _) => PathBuf::from(text),
        (None, Some(encoded)) => PathBuf::from(OsString::from_vec(base64(encoded)?)),
        _ => return None,
    };
    let text = data.get("lines")?.get("text").and_then(|t| t.as_str()).unwrap_or_default();
    Some((path, snippet(text, query)))
}

/// The line, cut to show the match with some text before it, and the page
/// a PDF line carries.
pub fn snippet(line: &str, query: &str) -> Snippet {
    let mut line = line.trim_end_matches(['\n', '\r']);
    let mut page = None;
    if let Some(rest) = line.strip_prefix(PAGE_START) {
        if let Some((number, text)) = rest.split_once(PAGE_END) {
            let digits: Option<String> =
                number.chars().map(|c| char::from_digit((c as u32).wrapping_sub(PAGE_DIGIT_0), 10)).collect();
            page = digits.and_then(|d| d.parse().ok());
            line = text;
        }
    }
    let line = line.trim();
    let lower = line.to_lowercase();
    let needle = query.to_lowercase();
    // Lowercasing kept the byte offsets only when the lengths match.
    let at = (lower.len() == line.len())
        .then(|| lower.find(&needle))
        .flatten()
        .filter(|&at| line.is_char_boundary(at) && line.is_char_boundary(at + needle.len()));
    let Some(at) = at else {
        return Snippet { text: line.chars().take(160).collect(), mark: None, page };
    };
    // About 40 characters before the match.
    let start = line[..at].char_indices().rev().nth(39).map_or(0, |(i, _)| i);
    let prefix = if start > 0 { "…" } else { "" };
    let text = format!("{prefix}{}", &line[start..]);
    let mark_at = prefix.len() + at - start;
    let mark_end = mark_at + needle.len();
    let mut text: String = text.chars().take(200).collect();
    if text.len() < mark_end {
        text = format!("{prefix}{}", &line[start..]);
    }
    let mark = (text.is_char_boundary(mark_at) && text.is_char_boundary(mark_end))
        .then_some((mark_at, mark_end));
    Snippet { mark, text, page }
}

fn base64(encoded: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(encoded).ok()
}

/// `QUACK_RG_PRE=1 quack <file>`: what `rg` searches in a PDF, the text of
/// its first 40 pages, each line marked with its page.
pub fn run_pre(file: &Path) -> i32 {
    const MAX_PRE_BYTES: usize = 8 * 1024 * 1024;
    let parent = std::os::unix::process::parent_id();
    // SAFETY: plain prctl on this process; dies with its `rg`.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
    }
    if std::os::unix::process::parent_id() != parent {
        return 1;
    }
    // Only where the kernel has no Landlock does the search read the PDF as before.
    if qk_media::sandbox::confine(&[file.to_path_buf()], None).is_err() && qk_media::sandbox::available() {
        return 1;
    }
    let mut command = Command::new("pdftotext");
    command
        .args(["-q", "-l", "40", "--"])
        .arg(file)
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    die_with_parent(&mut command);
    let Ok(mut child) = command.spawn() else { return 1 };
    let Some(mut stdout) = child.stdout.take() else {
        qk_core::procutil::end(&mut child);
        return 1;
    };
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let _ = stdout.by_ref().take((MAX_PRE_BYTES + 1) as u64).read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let bytes = loop {
        if let Ok(bytes) = rx.try_recv() {
            qk_core::procutil::end(&mut child);
            break bytes;
        }
        if Instant::now() >= deadline {
            qk_core::procutil::end(&mut child);
            return 1;
        }
        thread::sleep(Duration::from_millis(15));
    };
    let slice = if bytes.len() > MAX_PRE_BYTES { &bytes[..MAX_PRE_BYTES] } else { &bytes };
    let text = String::from_utf8_lossy(slice);
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(mark_pages(&text).as_bytes());
    0
}

/// `pdftotext` ends each page with a form feed; each line gets its page.
pub fn mark_pages(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 20);
    for (index, page) in text.split('\u{c}').enumerate() {
        for line in page.lines().filter(|l| !l.trim().is_empty()) {
            out.push(PAGE_START);
            out.extend((index + 1).to_string().chars().map(|d| {
                char::from_u32(PAGE_DIGIT_0 + d.to_digit(10).unwrap_or(0)).unwrap_or(PAGE_END)
            }));
            out.push(PAGE_END);
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pdf_line_keeps_its_page_and_the_match_is_marked() {
        let marked = mark_pages("capa\n\u{c}\nPágina dois: 6 criativos para Reels\n\u{c}");
        let line = marked.lines().nth(1).unwrap();
        let snippet = snippet(line, "Criativos");
        assert_eq!(snippet.page, Some(2));
        // The page number is not text rg can find.
        let twelve = mark_pages(&"x\n\u{c}".repeat(12));
        assert!(!twelve.contains("12") && super::snippet(twelve.lines().last().unwrap(), "x").page == Some(12));
        let (a, b) = snippet.mark.unwrap();
        assert_eq!(&snippet.text[a..b], "criativos");
        let long = format!("{}fechar 3 criativos", "x".repeat(80));
        let cut = super::snippet(&long, "criativos");
        assert!(cut.text.starts_with('…'));
        let (a, b) = cut.mark.unwrap();
        assert_eq!(&cut.text[a..b], "criativos");
    }

    #[test]
    fn rg_json_gives_the_file_even_when_its_name_is_not_utf8() {
        let line = r#"{"type":"match","data":{"path":{"bytes":"L3RtcC9jYWbpLnR4dA=="},"lines":{"text":"- fechar 3 criativos\n"},"line_number":3}}"#;
        let (path, snippet) = parse_match(line, "criativos").unwrap();
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(path.as_os_str().as_bytes(), b"/tmp/caf\xe9.txt");
        assert_eq!(snippet.text, "- fechar 3 criativos");
        assert!(parse_match(r#"{"type":"begin","data":{}}"#, "x").is_none());
    }

    /// The whole path with the real tools: a text file, a Markdown file and a
    /// PDF made here (the fixture PDF is an image), through a stand-in `pre`.
    #[test]
    fn finds_the_text_in_txt_md_and_pdf_and_leaves_no_rg_behind() {
        if Command::new("rg").arg("--version").output().is_err() || Command::new("pdftotext").arg("-v").output().is_err() {
            eprintln!("no rg or pdftotext: test skipped");
            return;
        }
        let root = std::env::temp_dir().join(format!("quack-content-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("node_modules")).unwrap();
        std::fs::write(root.join("notas.txt"), "pauta\n- fechar 3 criativos\n").unwrap();
        std::fs::write(root.join("roteiro.md"), "testar 2 Criativos com o gancho\n").unwrap();
        std::fs::write(root.join("outro.txt"), "nada aqui\n").unwrap();
        std::fs::write(root.join("node_modules/x.txt"), "criativos\n").unwrap();
        std::fs::write(root.join("briefing.pdf"), text_pdf("6 criativos para Reels")).unwrap();
        // pdftotext alone, page marks left to `mark_pages`'s own test.
        let pre = root.join("pre.sh");
        std::fs::write(&pre, "#!/bin/sh\nexec pdftotext -q -l 40 \"$1\" -\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&pre, std::fs::Permissions::from_mode(0o755)).unwrap();

        let searcher = ContentSearcher::new(egui::Context::default(), pre.clone());
        let query = ContentQuery {
            text: "criativos".into(),
            roots: vec![root.clone()],
            filter: SearchFilter::default(),
            exclude: Vec::new(),
            ..ContentQuery::default()
        };
        searcher.search(query.clone());
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut found = Vec::new();
        while Instant::now() < deadline {
            if let Some(last) = searcher.drain().into_iter().rfind(|d| d.done) {
                found = last.hits.into_iter().map(|(hit, _)| hit.name).collect();
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        found.sort();
        assert_eq!(found, ["briefing.pdf", "notas.txt", "roteiro.md"]);
        // A new search starts, and the searcher goes before it ends: its rg goes too.
        let images = SearchFilter { kind: Some(qk_index::KindFilter::Images), ..SearchFilter::default() };
        searcher.search(ContentQuery { filter: images, ..query });
        drop(searcher);
        thread::sleep(Duration::from_millis(300));
        let left = Command::new("pgrep").args(["-f", &format!("rg --json.*{}", root.display())]).output().unwrap();
        assert!(left.stdout.is_empty(), "rg ficou rodando");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rg_args_allows_local_mounts_and_skips_remote_ones() {
        let query = ContentQuery {
            text: "nota".into(),
            roots: vec![PathBuf::from("/home/ana")],
            filter: SearchFilter::default(),
            exclude: vec!["dist".into(), "relatorios/tmp".into(), "/opt/pesado".into()],
            ..ContentQuery::default()
        };
        let table = b"/dev/nvme1 /home/ana/SSD ext4 rw 0 0\nuser@nas:/drive /home/ana/Nuvem fuse.sshfs rw 0 0\n";
        let args: Vec<String> = rg_args_with(&query, Path::new("/bin/true"), Some(table))
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!args.iter().any(|a| a == "--one-file-system"));
        assert!(args.iter().any(|a| a == "!home/ana/Nuvem"));
        assert!(!args.iter().any(|a| a.contains("SSD")));
        assert!(args.iter().any(|a| a == "!**/.local/share/flatpak"));
        assert!(args.iter().any(|a| a == "!dist"));
        assert!(args.iter().any(|a| a == "!**/relatorios/tmp"));
        assert!(args.iter().any(|a| a == "!opt/pesado/**"));

        let fallback: Vec<String> = rg_args_with(&query, Path::new("/bin/true"), None)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(fallback.iter().any(|a| a == "--one-file-system"));
        assert!(fallback.iter().any(|a| a == "-m3"));
        assert!(fallback.iter().any(|a| a == "-i"));
        assert!(fallback.iter().any(|a| a == "-F"));

        let regex_q = ContentQuery { regex: true, case_sensitive: true, max_matches: Some(5), ..query };
        let regex_args: Vec<String> = rg_args_with(&regex_q, Path::new("/bin/true"), Some(table))
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(regex_args.iter().any(|a| a == "-m5"));
        assert!(!regex_args.iter().any(|a| a == "-i"));
        assert!(!regex_args.iter().any(|a| a == "-F"));
    }

    #[test]
    fn snippet_handles_multibyte_and_length_changing_case_folds() {
        let s = snippet("café 50%", "50%");
        assert_eq!(s.mark.map(|(a, b)| &s.text[a..b]), Some("50%"));
        let s = snippet("日本語 100%", "100%");
        assert_eq!(s.mark.map(|(a, b)| &s.text[a..b]), Some("100%"));
        let s = snippet("İéẞ", "é");
        assert_eq!(s.mark, None);
        let long = format!("prefixo {} alvo {}", "á".repeat(50), "é".repeat(220));
        let s = snippet(&long, "alvo");
        assert_eq!(s.mark.map(|(a, b)| &s.text[a..b]), Some("alvo"));
    }

    /// A one-page PDF with `text` in Helvetica, offsets counted.
    fn text_pdf(text: &str) -> Vec<u8> {
        let stream = format!("BT /F1 18 Tf 72 720 Td ({text}) Tj ET");
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
        pdf
    }

    #[test]
    fn escape_glob_prefixes_all_metacharacters_with_backslash() {
        assert_eq!(
            escape_glob(r"a!b\c*d?e[f]g{h}i"),
            r"a\!b\\c\*d\?e\[f\]g\{h\}i"
        );
    }
}
