//! The name suggested for a folder made from a selection: what the names
//! have in common, without the numbers that tell them apart.

use std::ffi::OsStr;

/// One word of a name: where it sits in the name and its text.
struct Word {
    start: usize,
    end: usize,
    /// Its position among all the words, numbers included.
    position: usize,
}

/// The words of `stem`, split at spaces, `_`, `-`, `.` and where letters
/// meet digits; the numbers are left out.
fn words(stem: &str) -> Vec<Word> {
    let mut words = Vec::new();
    let mut start = None;
    let mut digits = false;
    let mut position = 0;
    // A word with bytes that are not UTF-8 is left out: its text here is not
    // what is on disk, and the name would come out different.
    let mut close = |start: usize, end: usize, digits: bool, words: &mut Vec<Word>| {
        if !digits && !stem[start..end].contains('\u{fffd}') {
            words.push(Word { start, end, position });
        }
        position += 1;
    };
    for (at, c) in stem.char_indices() {
        let separator = matches!(c, ' ' | '_' | '-' | '.');
        match start {
            Some(from) if separator || c.is_ascii_digit() != digits => {
                close(from, at, digits, &mut words);
                start = (!separator).then_some(at);
            }
            None if !separator => start = Some(at),
            _ => {}
        }
        if !separator {
            digits = c.is_ascii_digit();
        }
    }
    if let Some(from) = start {
        close(from, stem.len(), digits, &mut words);
    }
    words
}

/// The name without its extension; a name that starts with a dot keeps it.
fn stem(name: &str) -> &str {
    match name.rfind('.') {
        Some(at) if at > 0 => &name[..at],
        _ => name,
    }
}

/// The longest run of words every name has, in the same order. `None` when
/// that is shorter than two characters.
pub fn group_name(names: &[&OsStr]) -> Option<String> {
    let texts: Vec<String> = names.iter().map(|n| n.to_string_lossy().into_owned()).collect();
    let (first, rest) = texts.split_first()?;
    let first_stem = stem(first);
    let first_words = words(first_stem);
    let others: Vec<Vec<String>> = rest
        .iter()
        .map(|t| {
            let s = stem(t);
            words(s).iter().map(|w| s[w.start..w.end].to_lowercase()).collect()
        })
        .collect();
    let lower: Vec<String> = first_words.iter().map(|w| first_stem[w.start..w.end].to_lowercase()).collect();
    for len in (1..=lower.len()).rev() {
        for from in 0..=lower.len() - len {
            let run = &lower[from..from + len];
            if !others.iter().all(|o| o.windows(len).any(|w| w == run)) {
                continue;
            }
            let picked = &first_words[from..from + len];
            // Kept as written when no number sat between the words.
            let joined = if picked.last()?.position - picked[0].position + 1 == len {
                first_stem[picked[0].start..picked[len - 1].end].to_string()
            } else {
                picked.iter().map(|w| &first_stem[w.start..w.end]).collect::<Vec<_>>().join(" ")
            };
            let name = joined.trim().to_string();
            if name.chars().count() >= 2 {
                return Some(name);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    fn group(names: &[&str]) -> Option<String> {
        let names: Vec<&OsStr> = names.iter().map(OsStr::new).collect();
        group_name(&names)
    }

    #[test]
    fn names_with_something_in_common() {
        let cases: &[(&[&str], Option<&str>)] = &[
            (&["IMG_2024-10_01.jpg", "IMG_2024-10_02.jpg", "IMG_2024-10_05.jpg"], Some("IMG")),
            (&["Relatório mensal jan.pdf", "Relatório mensal fev.pdf"], Some("Relatório mensal")),
            (&["foto 01 praia.png", "foto 02 praia.png"], Some("foto praia")),
            (&["capa-volume-07.png", "capa-volume-08.png"], Some("capa-volume")),
            (&["Contrato.pdf"], Some("Contrato")),
            (&["notas.txt", "planilha.csv"], None),
            (&["a1.txt", "a2.txt"], None),
            (&["2024.jpg", "2025.jpg"], None),
            (&[".bashrc", ".bashrc.bak"], Some("bashrc")),
        ];
        for (names, want) in cases {
            assert_eq!(group(names).as_deref(), *want, "{names:?}");
        }
        assert_eq!(group(&[]), None);
    }

    #[test]
    fn a_name_that_is_not_utf8_still_counts() {
        let odd = OsString::from_vec(b"viagem \xff 01.jpg".to_vec());
        let plain = OsString::from("viagem 02.jpg");
        assert_eq!(group_name(&[odd.as_os_str(), plain.as_os_str()]).as_deref(), Some("viagem"));
        let a = OsString::from_vec(b"f\xffoto 01.jpg".to_vec());
        let b = OsString::from_vec(b"f\xffoto 02.jpg".to_vec());
        assert_eq!(group_name(&[a.as_os_str(), b.as_os_str()]), None);
    }
}
