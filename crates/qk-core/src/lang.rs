//! The interface's language. Both texts sit side by side where they are used,
//! so the compiler checks that neither is missing and that their arguments match.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

/// English until `use_language` says otherwise: what tests and tools see.
static PORTUGUESE: AtomicBool = AtomicBool::new(false);

/// What the config asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    /// The system's.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "en", alias = "en-US")]
    English,
    #[serde(rename = "pt-BR", alias = "pt")]
    Portuguese,
}

/// Whether the interface speaks Portuguese.
pub fn pt() -> bool {
    PORTUGUESE.load(Ordering::Relaxed)
}

/// Applies the configured language to the whole process.
pub fn use_language(language: Language) {
    let portuguese = match language {
        Language::Auto => is_portuguese(|name| std::env::var(name).ok()),
        Language::English => false,
        Language::Portuguese => true,
    };
    PORTUGUESE.store(portuguese, Ordering::Relaxed);
}

/// Whether the locale is Portuguese, by the first variable that is set, in
/// the order the system itself reads them.
fn is_portuguese(var: impl Fn(&str) -> Option<String>) -> bool {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| var(name).filter(|value| !value.is_empty()))
        .is_some_and(|value| value.split(['_', '.', '@', '-']).next() == Some("pt"))
}

/// A number written with a point, with the language's own decimal mark.
pub fn decimal(number: String) -> String {
    if pt() { number.replace('.', ",") } else { number }
}

/// `tr!("Open", "Open")`: the text in the interface's language.
#[macro_export]
macro_rules! tr {
    ($en:literal, $pt:literal $(,)?) => {
        if $crate::lang::pt() { $pt } else { $en }
    };
}

/// `trf!("{} items", "{} items", n)`: `format!` in the interface's language.
#[macro_export]
macro_rules! trf {
    ($en:literal, $pt:literal $(, $($arg:tt)*)?) => {
        if $crate::lang::pt() { format!($pt $(, $($arg)*)?) } else { format!($en $(, $($arg)*)?) }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_locale_picks_the_language() {
        let with = |set: &[(&str, &str)]| {
            is_portuguese(|name| set.iter().find(|(n, _)| *n == name).map(|(_, v)| v.to_string()))
        };
        assert!(with(&[("LANG", "pt_BR.UTF-8")]));
        assert!(with(&[("LANG", "pt")]));
        assert!(!with(&[("LANG", "en_US.UTF-8")]));
        assert!(!with(&[]));
        // The first one set wins, and an empty one does not count.
        assert!(!with(&[("LC_ALL", "C.UTF-8"), ("LANG", "pt_BR.UTF-8")]));
        assert!(with(&[("LC_ALL", ""), ("LC_MESSAGES", "pt_PT.UTF-8"), ("LANG", "en_US.UTF-8")]));
    }
}
