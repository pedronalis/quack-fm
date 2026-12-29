//! Custom actions: a command the user writes, run on the selected files
//! without a shell. Each path is one argument, whatever it holds.
//!
//! Codes: `%f` the file (one run per file), `%F` every file (one run),
//! `%n` the file without its extension, `%d` its folder, `%%` a percent.
//! A command without codes gets the files at its end, in one run.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserAction {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub kinds: ActionKinds,
    /// The chord that runs it on the selection, as `KeyBinding::format` writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
}

/// What an action is offered for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActionKinds {
    #[default]
    All,
    Images,
    Videos,
    Folders,
}

impl ActionKinds {
    pub const ALL: [ActionKinds; 4] = [Self::All, Self::Images, Self::Videos, Self::Folders];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => tr!("Everything", "Tudo"),
            Self::Images => tr!("Images", "Imagens"),
            Self::Videos => tr!("Videos", "Vídeos"),
            Self::Folders => tr!("Folders", "Pastas"),
        }
    }
}

/// The `actions` list of the config, skipping an entry that is not an action
/// rather than losing the whole file to it.
pub fn lenient_list<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<UserAction>, D::Error> {
    let values = Vec::<toml::Value>::deserialize(deserializer)?;
    Ok(values.into_iter().filter_map(|value| value.try_into().ok()).collect())
}

/// The words of a command line: spaces split them, '…' and "…" quote, and a
/// backslash outside single quotes takes the next character as it is.
pub fn split(command: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote = None;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"') | None, '\\') => {
                word.push(chars.next()?);
                started = true;
            }
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (None, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        words.push(word);
    }
    Some(words)
}

/// The codes in a word, `%%` skipped.
fn codes_in(word: &str) -> Vec<char> {
    let mut codes = Vec::new();
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            if let Some(code) = chars.next().filter(|&c| c != '%') {
                codes.push(code);
            }
        }
    }
    codes
}

/// Each run's program and arguments for `files`, or what is wrong with the command.
pub fn expand(command: &str, files: &[PathBuf]) -> Result<Vec<Vec<OsString>>, String> {
    let words = split(command).ok_or(tr!("Unclosed quote", "Aspas sem fechar"))?;
    let Some(program) = words.first() else { return Err(tr!("Empty command", "Comando vazio").into()) };
    if program.contains('%') {
        return Err(tr!("The command must start with the program", "O comando começa pelo programa").into());
    }
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let all = words.iter().any(|w| w == "%F");
    let codes: Vec<char> = words.iter().filter(|w| *w != "%F").flat_map(|w| codes_in(w)).collect();
    if codes.contains(&'F') {
        return Err(tr!("%F must stand alone", "%F fica sozinho").into());
    }
    let per_file = codes.iter().any(|c| matches!(c, 'f' | 'n' | 'd'));
    if all && per_file {
        return Err(tr!("%F can't be mixed with %f, %n or %d", "%F não se mistura com %f, %n ou %d").into());
    }
    let coded = all || per_file;
    let one = |file: &Path| -> Result<Vec<OsString>, String> {
        let mut args = Vec::new();
        for word in &words {
            if word == "%F" {
                args.extend(files.iter().map(|f| f.as_os_str().to_owned()));
                continue;
            }
            let mut arg = OsString::new();
            let mut chars = word.chars();
            while let Some(c) = chars.next() {
                if c != '%' {
                    arg.push(c.encode_utf8(&mut [0; 4]));
                    continue;
                }
                match chars.next() {
                    Some('f') => arg.push(file),
                    Some('n') => arg.push(file.with_extension("")),
                    Some('d') => arg.push(file.parent().unwrap_or(Path::new("/"))),
                    Some('%') => arg.push("%"),
                    Some(other) => return Err(trf!("Unknown code: %{other}", "Código desconhecido: %{other}")),
                    None => return Err(tr!("% without a code at the end", "% sem código no fim").into()),
                }
            }
            args.push(arg);
        }
        if !coded {
            args.extend(files.iter().map(|f| f.as_os_str().to_owned()));
        }
        Ok(args)
    };
    if per_file { files.iter().map(|f| one(f)).collect() } else { Ok(vec![one(&files[0])?]) }
}

/// Runs them one after the other in `dir`, stopping at the first that fails;
/// the error is the program's last line on stderr. Stderr goes to a file, not
/// a pipe: a helper the program leaves behind cannot hold the wait open.
pub fn run(runs: &[Vec<OsString>], dir: &Path) -> Result<(), String> {
    use std::io::{Read, Seek};
    for run in runs {
        let program = run[0].to_string_lossy().into_owned();
        let mut log = tempfile::tempfile().map_err(|err| format!("{program}: {err}"))?;
        let stderr = log.try_clone().map_err(|err| format!("{program}: {err}"))?;
        let status = Command::new(&run[0])
            .args(&run[1..])
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .status()
            .map_err(|err| match err.kind() {
                std::io::ErrorKind::NotFound => trf!("{program} not found", "{program} não encontrado"),
                _ => format!("{program}: {err}"),
            })?;
        if !status.success() {
            // The last 4 KiB hold the last line.
            let len = log.seek(std::io::SeekFrom::End(0)).unwrap_or(0);
            let _ = log.seek(std::io::SeekFrom::Start(len.saturating_sub(4096)));
            let mut tail = Vec::new();
            let _ = log.read_to_end(&mut tail);
            let text = String::from_utf8_lossy(&tail);
            let line = text.lines().rev().find(|l| !l.trim().is_empty()).map(str::trim);
            return Err(line.map_or_else(|| trf!("{program} ended with an error", "{program} terminou com erro"), str::to_string));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(runs: Vec<Vec<OsString>>) -> Vec<Vec<String>> {
        runs.into_iter().map(|r| r.into_iter().map(|a| a.to_string_lossy().into_owned()).collect()).collect()
    }

    #[test]
    fn codes_expand_per_file_or_all_at_once_without_a_shell() {
        let files = [PathBuf::from("/c/capa 08.png"), PathBuf::from("/c/x.tar.zst")];
        assert_eq!(
            args(expand("magick %f %n.jpg", &files).unwrap()),
            [["magick", "/c/capa 08.png", "/c/capa 08.jpg"], ["magick", "/c/x.tar.zst", "/c/x.tar.jpg"]]
        );
        assert_eq!(args(expand("zip -r out.zip %F", &files).unwrap()), [["zip", "-r", "out.zip", "/c/capa 08.png", "/c/x.tar.zst"]]);
        // No code: the files go at the end, in one run.
        assert_eq!(args(expand("gimp", &files).unwrap()), [["gimp", "/c/capa 08.png", "/c/x.tar.zst"]]);
        // Quotes keep one word; codes still expand in them; %% is a percent.
        assert_eq!(
            args(expand(r#"cp '%f' "%d/copia de %%f.png" a\ b"#, &files[..1]).unwrap()),
            [["cp", "/c/capa 08.png", "/c/copia de %f.png", "a b"]]
        );
        // A shell character is just a character: no shell runs it.
        assert_eq!(args(expand("echo ;rm %f", &files[..1]).unwrap()), [["echo", ";rm", "/c/capa 08.png"]]);
        assert_eq!(expand("cp %x", &files).unwrap_err(), "Unknown code: %x");
        assert_eq!(expand("cp 'a", &files).unwrap_err(), "Unclosed quote");
        assert_eq!(expand("zip a%F", &files).unwrap_err(), "%F must stand alone");
        assert!(expand("tool --out %d %F", &files).is_err());
        // An escaped percent is no code: the files still go at the end.
        assert_eq!(args(expand("date +%%d", &files[..1]).unwrap()), [["date", "+%d", "/c/capa 08.png"]]);
        assert!(expand("  ", &files).is_err());
    }

    #[test]
    fn a_broken_action_drops_alone_and_the_rest_of_the_config_stays() {
        #[derive(Deserialize)]
        struct Holder {
            #[serde(deserialize_with = "lenient_list")]
            actions: Vec<UserAction>,
        }
        let text = r#"
            [[actions]]
            name = "Convert to JPG"
            command = "magick %f %n.jpg"
            kinds = "images"
            shortcut = "Ctrl+Alt+J"
            [[actions]]
            name = 3
            [[actions]]
            name = "Open in Gimp"
            command = "gimp"
        "#;
        let holder: Holder = toml::from_str(text).unwrap();
        assert_eq!(holder.actions.len(), 2);
        assert_eq!(holder.actions[0].kinds, ActionKinds::Images);
        assert_eq!(holder.actions[1].kinds, ActionKinds::All);
        assert_eq!(holder.actions[0].shortcut.as_deref(), Some("Ctrl+Alt+J"));
        assert_eq!(holder.actions[1].shortcut, None);
        assert!(!toml::to_string(&holder.actions[1]).unwrap().contains("shortcut"));
    }

    #[test]
    fn a_run_reports_a_missing_program_and_a_failing_one() {
        let dir = std::env::temp_dir();
        assert_eq!(run(&[vec!["quack-sem-programa".into()]], &dir).unwrap_err(), "quack-sem-programa not found");
        let fail = vec!["sh".into(), "-c".into(), "echo deu ruim >&2; exit 3".into()];
        assert_eq!(run(&[fail], &dir).unwrap_err(), "deu ruim");
        assert!(run(&[vec!["true".into()]], &dir).is_ok());
    }
}
