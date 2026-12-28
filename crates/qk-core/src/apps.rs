//! Desktop applications and MIME associations. Call only from workers.
pub mod icons;
pub mod mime;
use crate::mime::data_dirs;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopApp {
    pub id: String,
    pub name: String,
    pub exec: String,
    pub icon: Option<String>,
    pub mimes: Vec<String>,
    pub terminal: bool,
    /// `Categories` holds `FileManager`.
    pub file_manager: bool,
    /// `NoDisplay=true`: kept out of menus/pickers, still resolvable as an explicit default.
    pub no_display: bool,
}
/// Installed visible applications, with higher-priority desktop IDs masking lower ones.
pub fn all_apps() -> Vec<DesktopApp> {
    catalog(&application_dirs())
        .into_iter()
        .filter(|app| !app.no_display)
        .collect()
}

/// Every installed application entry including `NoDisplay=true`, for explicit defaults/associations.
pub fn all_entries() -> Vec<DesktopApp> {
    catalog(&application_dirs())
}

pub fn application_dirs() -> Vec<PathBuf> {
    data_dirs()
        .into_iter()
        .map(|dir| dir.join("applications"))
        .collect()
}

fn catalog(dirs: &[PathBuf]) -> Vec<DesktopApp> {
    let mut seen = std::collections::HashSet::new();
    let mut apps = Vec::new();
    for dir in dirs {
        let mut entries = Vec::new();
        desktop_files(dir, dir, &mut entries);
        entries.sort();
        for (id, path) in entries {
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Some(app) = parse_desktop(&id, &text) {
                    apps.push(app);
                }
            }
        }
    }
    apps.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.id.cmp(&b.id))
    });
    apps
}

fn desktop_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            desktop_files(root, &path, out);
        } else if path.extension().is_some_and(|ext| ext == "desktop") {
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let Some(relative) = relative.to_str() else {
                continue;
            };
            out.push((relative.replace('/', "-"), path));
        }
    }
}

fn desktop_path(id: &str) -> Option<PathBuf> {
    for dir in application_dirs() {
        let direct = dir.join(id);
        if direct.is_file() {
            return Some(direct);
        }
        let mut entries = Vec::new();
        desktop_files(&dir, &dir, &mut entries);
        if let Some((_, path)) = entries.into_iter().find(|(key, _)| key == id) {
            return Some(path);
        }
    }
    None
}

fn parse_desktop(id: &str, text: &str) -> Option<DesktopApp> {
    let mut section = false;
    let mut fields = std::collections::HashMap::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line == "[Desktop Entry]";
        } else if section && !line.starts_with('#') {
            if let Some((key, value)) = line.split_once('=') {
                fields.insert(key.trim(), value.trim());
            }
        }
    }
    if fields.get("Type") != Some(&"Application")
        || fields.get("Hidden") == Some(&"true")
    {
        return None;
    }
    let no_display = fields.get("NoDisplay") == Some(&"true");
    if fields
        .get("TryExec")
        .is_some_and(|exec| unescape_value(exec).is_none_or(|e| !executable_exists(&e)))
    {
        return None;
    }
    let mut name = *fields.get("Name")?;
    let locale = std::env::var("LC_ALL")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("LC_MESSAGES").ok().filter(|v| !v.is_empty()))
        .or_else(|| std::env::var("LANG").ok())
        .unwrap_or_default();
    let locale = locale.split('.').next().unwrap_or("");
    for key in [
        format!("Name[{locale}]"),
        format!("Name[{}]", locale.split('_').next().unwrap_or("")),
    ] {
        if let Some(localized) = fields.get(key.as_str()) {
            name = localized;
            break;
        }
    }
    let app = DesktopApp {
        id: id.to_string(),
        name: unescape_value(name)?,
        exec: fields.get("Exec")?.to_string(),
        icon: fields
            .get("Icon")
            .and_then(|s| unescape_value(s))
            .filter(|s| !s.is_empty()),
        mimes: fields
            .get("MimeType")
            .unwrap_or(&"")
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        terminal: fields.get("Terminal") == Some(&"true"),
        file_manager: fields.get("Categories").is_some_and(|c| c.split(';').any(|c| c == "FileManager")),
        no_display,
    };
    // Validate without resolving %k or touching file paths.
    expand_command(&app, &[], None)?;
    Some(app)
}

pub fn executable_exists(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let executable = |path: &Path| {
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        return executable(Path::new(program));
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|p| executable(&p.join(program))))
}

/// Default first, explicit additions next, then declared types; blocked IDs never appear.
/// Explicit defaults/additions may resolve `NoDisplay=true` apps; declared-only entries stay visible.
pub fn apps_for(mime: &str) -> Vec<DesktopApp> {
    let apps = all_entries();
    let lists: Vec<_> = mimeapps_lists()
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .collect();
    let chain = crate::mime::Lineage::load().chain(mime);
    associated(&apps, &lists, &chain)
}

fn associated(apps: &[DesktopApp], lists: &[String], chain: &[String]) -> Vec<DesktopApp> {
    let mut out = Vec::new();
    let mut per_mime_blocked: std::collections::HashMap<&str, std::collections::HashSet<String>> =
        std::collections::HashMap::new();
    for mime in chain {
        let mut blocked = std::collections::HashSet::new();
        let mut allowed = std::collections::HashSet::new();
        for text in lists {
            for id in list_entries(text, "Removed Associations", mime) {
                if !allowed.contains(&id) {
                    blocked.insert(id);
                }
            }
            for id in list_entries(text, "Added Associations", mime) {
                if !blocked.contains(&id) {
                    allowed.insert(id);
                }
            }
        }
        per_mime_blocked.insert(mime.as_str(), blocked);
    }
    let is_blocked = |mime: &str, id: &str| {
        per_mime_blocked.get(mime).is_some_and(|b| b.contains(id))
    };
    let mut add = |mime: &str, id: &str, allow_hidden: bool| {
        if !is_blocked(mime, id) && !out.iter().any(|app: &DesktopApp| app.id == id) {
            if let Some(app) = apps.iter().find(|app| app.id == id && (allow_hidden || !app.no_display)) {
                out.push(app.clone());
            }
        }
    };
    'default: for mime in chain {
        for text in lists {
            for id in list_entries(text, "Default Applications", mime) {
                if !is_blocked(mime, &id) && apps.iter().any(|app| app.id == id) {
                    add(mime, &id, true);
                    break 'default;
                }
            }
        }
    }
    for mime in chain {
        for text in lists {
            for id in list_entries(text, "Added Associations", mime) {
                add(mime, &id, true);
            }
        }
    }
    for mime in chain {
        for app in apps.iter().filter(|app| !app.no_display && app.mimes.contains(mime)) {
            add(mime, &app.id, false);
        }
    }
    out
}

pub fn default_app(mime: &str) -> Option<String> {
    apps_for(mime).first().map(|app| app.id.clone())
}

/// Expands Desktop Entry field codes exactly once; no shell or UTF-8 conversion of paths.
pub fn command_for(app: &DesktopApp, paths: &[PathBuf]) -> Option<(OsString, Vec<OsString>)> {
    let location = app
        .exec
        .contains("%k")
        .then(|| desktop_path(&app.id))
        .flatten();
    expand_command(app, paths, location.as_deref())
}

fn unescape_value(value: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            's' => out.push(' '),
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '\\' => out.push('\\'),
            // Exec quoting has its own escaping pass after the general string pass.
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    Some(out)
}

fn exec_tokens(exec: &str) -> Option<Vec<String>> {
    let exec = unescape_value(exec)?;
    let mut chars = exec.chars().peekable();
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quoted = false;
    let mut started = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => {
                let next = chars.next()?;
                if !matches!(next, '"' | '`' | '$' | '\\') {
                    return None;
                }
                token.push(next);
                started = true;
            }
            '%' if quoted => {
                if chars.next()? != '%' {
                    return None;
                }
                token.push_str("%%");
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    tokens.push(std::mem::take(&mut token));
                    started = false;
                }
            }
            c if !quoted && "'\\><~|&;$*?#()`".contains(c) => return None,
            c => {
                token.push(c);
                started = true;
            }
        }
    }
    if quoted {
        return None;
    }
    if started {
        tokens.push(token);
    }
    Some(tokens)
}

/// Single-file entries need one child per selected path.
pub fn single_file(app: &DesktopApp) -> bool {
    exec_tokens(&app.exec).is_some_and(|tokens| {
        tokens.iter().any(|token| {
            let mut chars = token.chars();
            while let Some(c) = chars.next() {
                if c == '%' && matches!(chars.next(), Some('f' | 'u')) {
                    return true;
                }
            }
            false
        })
    })
}

fn expand_command(
    app: &DesktopApp,
    paths: &[PathBuf],
    location: Option<&Path>,
) -> Option<(OsString, Vec<OsString>)> {
    let tokens = exec_tokens(&app.exec)?;
    let mut args = Vec::new();
    let mut file_code = false;
    for (index, token) in tokens.iter().enumerate() {
        if index == 0 && (token.is_empty() || token.contains(['%', '='])) {
            return None;
        }
        if matches!(token.as_str(), "%F" | "%U" | "%i") {
            match token.as_str() {
                "%i" => {
                    if let Some(icon) = &app.icon {
                        args.extend([OsString::from("--icon"), icon.into()]);
                    }
                }
                code => {
                    if file_code {
                        return None;
                    }
                    file_code = true;
                    args.extend(paths.iter().map(|p| {
                        if code == "%F" {
                            p.as_os_str().into()
                        } else {
                            crate::paths::path_to_uri(p).into()
                        }
                    }));
                }
            }
            continue;
        }
        let mut chars = token.chars();
        let mut arg = OsString::new();
        let mut keep = token.is_empty();
        while let Some(c) = chars.next() {
            if c != '%' {
                arg.push(c.to_string());
                keep = true;
                continue;
            }
            match chars.next()? {
                '%' => {
                    arg.push("%");
                    keep = true;
                }
                'c' => {
                    arg.push(&app.name);
                    keep = true;
                }
                'k' => {
                    if let Some(path) = location {
                        arg.push(path);
                        keep = true;
                    }
                }
                code @ ('f' | 'u') => {
                    if file_code {
                        return None;
                    }
                    file_code = true;
                    if let Some(path) = paths.first() {
                        if code == 'f' {
                            arg.push(path);
                        } else {
                            arg.push(crate::paths::path_to_uri(path));
                        }
                        keep = true;
                    }
                }
                'd' | 'D' | 'n' | 'N' | 'v' | 'm' => {}
                _ => return None,
            }
        }
        if keep {
            args.push(arg);
        }
    }
    if !file_code && !paths.is_empty() {
        args.extend(paths.iter().map(|p| p.as_os_str().into()));
    }
    if args.is_empty() {
        return None;
    }
    let program = args.remove(0);
    Some((program, args))
}

fn set_default_at(path: &Path, mime: &str, id: &str) -> io::Result<()> {
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::os::fd::AsRawFd;
    if !valid_mime(mime) || !valid_id(id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid MIME or desktop ID",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing config directory"))?;
    std::fs::create_dir_all(parent)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(parent.join(".quack-mimeapps.lock"))?;
    // SAFETY: lock owns a valid descriptor; flock is released when it drops.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(io::Error::other("mimeapps.list is a symbolic link"));
    }
    let before = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let after = replace_default(&before, mime, id);
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = parent.join(format!(
        ".mimeapps-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| {
        if let Ok(meta) = std::fs::metadata(path) {
            file.set_permissions(meta.permissions())?;
        }
        file.write_all(after.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn valid_mime(mime: &str) -> bool {
    mime.split_once('/')
        .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty())
        && mime
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/!#$&^_.+-".contains(&c))
}
fn valid_id(id: &str) -> bool {
    id.ends_with(".desktop")
        && !id.starts_with('.')
        && !id.contains(['/', '\\', ';', '=', '[', ']'])
        && !id.chars().any(char::is_control)
}

fn replace_default(text: &str, mime: &str, id: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::new();
    let mut section = "";
    let mut found_section = false;
    let mut written = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if section == "[Default Applications]" && !written {
                out.push_str(&format!("{mime}={id};{newline}"));
                written = true;
            }
            section = trimmed;
            found_section |= section == "[Default Applications]";
        }
        if section == "[Default Applications]"
            && trimmed
                .split_once('=')
                .is_some_and(|(key, _)| key.trim() == mime)
        {
            if !written {
                out.push_str(&format!("{mime}={id};"));
                if line.ends_with('\n') {
                    out.push_str(newline);
                }
                written = true;
            }
        } else if section == "[Removed Associations]"
            && trimmed
                .split_once('=')
                .is_some_and(|(key, _)| key.trim() == mime)
        {
            let (_, value) = trimmed.split_once('=').unwrap();
            let kept: Vec<&str> = value
                .split(';')
                .map(str::trim)
                .filter(|entry| !entry.is_empty() && *entry != id)
                .collect();
            if !kept.is_empty() {
                out.push_str(&format!("{mime}={};", kept.join(";")));
                if line.ends_with('\n') {
                    out.push_str(newline);
                }
            }
        } else {
            out.push_str(line);
        }
    }
    if !written {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(newline);
        }
        if !found_section {
            out.push_str(&format!("[Default Applications]{newline}"));
        }
        out.push_str(&format!("{mime}={id};{newline}"));
    }
    out
}
pub fn set_default(mime: &str, id: &str) -> io::Result<()> {
    set_default_at(&config_home().join("mimeapps.list"), mime, id)
}
fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::places::home().join(".config"))
}
/// The `;`-separated desktop entries for `mime` under `[section]`.
pub(super) fn list_entries(text: &str, section: &str, mime: &str) -> Vec<String> {
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            inside = name == section;
        } else if inside {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == mime {
                    return value
                        .split(';')
                        .map(str::trim)
                        .filter(|d| !d.is_empty())
                        .map(str::to_string)
                        .collect();
                }
            }
        }
    }
    Vec::new()
}

/// Every `mimeapps.list`, most important first: per desktop, then plain, in
/// the config dirs and then the data dirs' `applications`.
pub fn mimeapps_lists() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let config_dirs = std::env::var("XDG_CONFIG_DIRS").unwrap_or_else(|_| "/etc/xdg".to_string());
    let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let dirs = std::iter::once(config_home)
        .chain(
            config_dirs
                .split(':')
                .filter(|d| !d.is_empty())
                .map(PathBuf::from),
        )
        .chain(data_dirs().into_iter().map(|dir| dir.join("applications")));
    let mut lists = Vec::new();
    for dir in dirs {
        lists.extend(
            desktops
                .iter()
                .map(|d| dir.join(format!("{d}-mimeapps.list"))),
        );
        lists.push(dir.join("mimeapps.list"));
    }
    lists
}

#[cfg(test)]
mod tests;
