//! Canonical keyboard shortcut table, parser, and normalizer shared by
//! Settings and input dispatch.

/// Every shortcut shown in Settings › Keyboard: `(id, in Portuguese, default_parts)`.
/// The id is the English label, and what `[keybindings]` in the config goes by.
pub const SHORTCUTS: [(&str, &str, &[&str]); 22] = [
    ("Search", "Buscar", &["Ctrl", "F"]),
    ("Connect to server", "Conectar a servidor", &["Ctrl", "K"]),
    ("Quick Look", "Quick Look", &["Space"]),
    ("Go to folder", "Ir para pasta", &["Ctrl", "L"]),
    ("Back", "Voltar", &["Ctrl", "["]),
    ("Forward", "Avançar", &["Ctrl", "]"]),
    ("Parent folder", "Pasta acima", &["Ctrl", "↑"]),
    ("Open", "Abrir", &["Ctrl", "↓"]),
    ("Open in new tab", "Abrir em nova aba", &["Ctrl", "Enter"]),
    ("New folder", "Nova pasta", &["Ctrl", "Shift", "N"]),
    ("Group into folder", "Agrupar em pasta", &["Ctrl", "Alt", "N"]),
    ("Rename", "Renomear", &["F2"]),
    ("Duplicate", "Duplicar", &["Ctrl", "D"]),
    ("Delete permanently", "Apagar para sempre", &["Shift", "Del"]),
    ("Info", "Informações", &["Ctrl", "I"]),
    ("Undo", "Desfazer", &["Ctrl", "Z"]),
    ("Switch view", "Trocar de vista", &["Ctrl", "1", "…", "4"]),
    ("Item size", "Tamanho dos itens", &["Ctrl", "=", "−", "0"]),
    ("Hidden files", "Arquivos ocultos", &["Ctrl", "H"]),
    ("New tab", "Nova aba", &["Ctrl", "T"]),
    ("New window", "Nova janela", &["Ctrl", "N"]),
    ("Settings", "Configurações", &["Ctrl", ","]),
];

/// Keys with a job that Settings › Keyboard does not list, so nothing else may
/// take them: `(in English, in Portuguese, chords)`.
const FIXED: [(&str, &str, &[&str]); 22] = [
    ("Copy", "Copiar", &["Ctrl+C"]),
    ("Cut", "Recortar", &["Ctrl+X"]),
    ("Paste", "Colar", &["Ctrl+V"]),
    ("Select all", "Selecionar tudo", &["Ctrl+A"]),
    ("Invert selection", "Inverter seleção", &["Ctrl+Shift+I"]),
    ("Select by pattern", "Selecionar por padrão", &["Ctrl+S"]),
    ("Sort by", "Ordenar por", &["Ctrl+Shift+S", "Ctrl+Alt+S"]),
    ("Redo", "Refazer", &["Ctrl+Shift+Z"]),
    ("Move to Trash", "Mover para a Lixeira", &["Del"]),
    ("Create link", "Criar atalho", &["Ctrl+Shift+M"]),
    ("Search here", "Buscar aqui", &["Ctrl+Shift+F"]),
    ("Close tab", "Fechar aba", &["Ctrl+W"]),
    ("Reopen closed tab", "Reabrir aba fechada", &["Ctrl+Shift+T"]),
    ("Switch tab", "Trocar de aba", &["Ctrl+Tab", "Ctrl+Shift+Tab"]),
    ("Switch view", "Trocar de vista", &["Ctrl+1", "Ctrl+2", "Ctrl+3", "Ctrl+4"]),
    ("Item size", "Tamanho dos itens", &["Ctrl+=", "Ctrl++", "Ctrl+Shift+=", "Ctrl+Shift++", "Ctrl+-", "Ctrl+0"]),
    ("Parent folder", "Pasta acima", &["Alt+Up"]),
    ("Preview panel", "Painel de prévia", &["Alt+P"]),
    ("Two panes", "Dois painéis", &["F3"]),
    ("Next region", "Próxima região", &["F6", "Shift+F6"]),
    ("Commands", "Comandos", &["Ctrl+Shift+P"]),
    ("Quit", "Sair", &["Ctrl+Q"]),
];

/// Shortcuts that hold a single rebindable chord (range hints like `Ctrl+1…4` are fixed).
pub fn is_rebindable(id: &str) -> bool {
    !matches!(id, "Switch view" | "Item size")
}

/// Default chord string for `id`, if any.
pub fn default_binding(id: &str) -> Option<String> {
    SHORTCUTS.iter().find(|(i, ..)| *i == id).map(|(.., keys)| keys.join("+"))
}

/// Parsed, normalized keyboard chord with distinct modifier bits.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyBinding {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub super_key: bool,
    /// Canonical key name (e.g. `"A"`, `"0"`, `"F2"`, `"Space"`, `"ArrowUp"`, `","`).
    pub key: String,
}

impl KeyBinding {
    /// Canonical display/storage format (`"Ctrl+Shift+K"`, `"F2"`, `"Space"`).
    pub fn format(&self) -> String {
        let mut parts = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.super_key {
            parts.push("Super");
        }
        parts.push(display_key(&self.key));
        parts.join("+")
    }

    /// True if all modifiers match strictly (no extra modifier pressed).
    pub fn matches_modifiers(&self, ctrl: bool, shift: bool, alt: bool, super_key: bool) -> bool {
        self.ctrl == ctrl && self.shift == shift && self.alt == alt && self.super_key == super_key
    }

    /// Whether a custom action may have it: with Ctrl, Alt or Super, or an F
    /// key. A letter alone finds a file by its name, and an arrow walks the list.
    pub fn suits_an_action(&self) -> bool {
        let f_key = self.key.strip_prefix('F').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        self.ctrl || self.alt || self.super_key || f_key
    }
}

/// Who wants a chord: the one it has already does not stand in its way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asking<'a> {
    Shortcut(&'a str),
    /// A custom action by its place in the list, `None` for a new one.
    Action(Option<usize>),
}

/// What `chord` does already, by the name on screen.
pub fn taken_by(chord: &KeyBinding, config: &crate::config::Config, asking: Asking) -> Option<String> {
    let same = |spec: &str| parse(spec).as_ref() == Some(chord);
    let name = |english: &str, portuguese: &str| if crate::lang::pt() { portuguese.into() } else { english.into() };
    for (id, portuguese, keys) in SHORTCUTS {
        // A chord typed wrong in the file leaves the default in place.
        let own = config.keybindings.get(id).filter(|spec| parse(spec).is_some());
        if asking != Asking::Shortcut(id) && is_rebindable(id) && own.map_or_else(|| same(&keys.join("+")), |spec| same(spec)) {
            return Some(name(id, portuguese));
        }
    }
    if let Some((english, portuguese, _)) = FIXED.iter().find(|(.., chords)| chords.iter().any(|spec| same(spec))) {
        return Some(name(english, portuguese));
    }
    let mut actions = config.actions.iter().enumerate();
    actions
        .find(|(index, action)| asking != Asking::Action(Some(*index)) && action.shortcut.as_deref().is_some_and(same))
        .map(|(_, action)| action.name.clone())
}

/// Parses a chord like `"ctrl + shift + k"`, `"f12"`, `"Super+Tab"`, `"Ctrl+["`.
pub fn parse(spec: &str) -> Option<KeyBinding> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    let mut super_key = false;
    let mut key: Option<String> = None;

    // Handle trailing literal `+` (e.g. `"Ctrl++"`).
    let mut raw_parts: Vec<&str> = trimmed.split('+').collect();
    if raw_parts.len() >= 2 && raw_parts.last() == Some(&"") && raw_parts[raw_parts.len() - 2].is_empty() {
        raw_parts.pop();
        let last = raw_parts.len() - 1;
        raw_parts[last] = "+";
    }

    for raw in raw_parts {
        let part = raw.trim();
        if part.is_empty() {
            return None;
        }
        let lower = part.to_lowercase();
        match lower.as_str() {
            "ctrl" | "control" => ctrl = true,
            "shift" => shift = true,
            "alt" => alt = true,
            "super" | "meta" | "win" => super_key = true,
            _ => {
                if key.is_some() {
                    return None;
                }
                key = Some(canonical_key(part)?);
            }
        }
    }

    Some(KeyBinding { ctrl, shift, alt, super_key, key: key? })
}

/// Returns the canonical string form of `spec`, or `None` if invalid.
pub fn normalize(spec: &str) -> Option<String> {
    parse(spec).map(|b| b.format())
}

fn canonical_key(raw: &str) -> Option<String> {
    let lower = raw.to_lowercase();
    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u8>() {
            if (1..=35).contains(&n) && rest == n.to_string() {
                return Some(format!("F{n}"));
            }
        }
    }
    let named = match lower.as_str() {
        "space" | "espaço" | "espaco" => "Space",
        "enter" | "return" => "Enter",
        "tab" => "Tab",
        "backspace" | "bs" => "Backspace",
        "escape" | "esc" => "Escape",
        "delete" | "del" => "Delete",
        "insert" | "ins" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" | "pgup" => "PageUp",
        "pagedown" | "pgdn" => "PageDown",
        "arrowup" | "up" | "↑" => "ArrowUp",
        "arrowdown" | "down" | "↓" => "ArrowDown",
        "arrowleft" | "left" | "←" => "ArrowLeft",
        "arrowright" | "right" | "→" => "ArrowRight",
        "," | "comma" => ",",
        "." | "period" => ".",
        "/" | "slash" => "/",
        ";" | "semicolon" => ";",
        "'" | "quote" => "'",
        "[" | "openbracket" => "[",
        "]" | "closebracket" => "]",
        "\\" | "backslash" => "\\",
        "-" | "−" | "minus" => "-",
        "=" | "equals" => "=",
        "+" | "plus" => "+",
        "`" | "backtick" => "`",
        _ => {
            if lower.len() == 1 {
                let ch = lower.chars().next()?;
                if ch.is_ascii_alphanumeric() {
                    return Some(ch.to_ascii_uppercase().to_string());
                }
            }
            return None;
        }
    };
    Some(named.to_string())
}

fn display_key(canonical: &str) -> &str {
    match canonical {
        "Space" => tr!("Space", "Espaço"),
        "Delete" => "Del",
        "ArrowUp" => "↑",
        "ArrowDown" => "↓",
        "ArrowLeft" => "←",
        "ArrowRight" => "→",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chord_has_one_owner() {
        let mut config = crate::config::Config::default();
        let owner = |config: &crate::config::Config, spec: &str, asking| taken_by(&parse(spec).unwrap(), config, asking);
        let new = Asking::Action(None);
        assert_eq!(owner(&config, "ctrl+d", new).as_deref(), Some("Duplicate"));
        assert_eq!(owner(&config, "Ctrl+D", Asking::Shortcut("Duplicate")), None);
        assert_eq!(owner(&config, "Ctrl+C", new).as_deref(), Some("Copy"));
        assert_eq!(owner(&config, "Ctrl+2", Asking::Shortcut("Search")).as_deref(), Some("Switch view"));
        assert_eq!(owner(&config, "Ctrl+Alt+J", new), None);

        // Moved elsewhere, a shortcut leaves its old chord free; typed wrong, it does not.
        config.keybindings.insert("Duplicate".into(), "Ctrl+J".into());
        config.keybindings.insert("Undo".into(), "Ctrl+Nada".into());
        assert_eq!(owner(&config, "Ctrl+D", new), None);
        assert_eq!(owner(&config, "Ctrl+J", new).as_deref(), Some("Duplicate"));
        assert_eq!(owner(&config, "Ctrl+Z", new).as_deref(), Some("Undo"));

        config.actions.push(crate::exec::UserAction {
            name: "Convert to JPG".into(),
            command: "magick %f %n.jpg".into(),
            kinds: Default::default(),
            shortcut: Some("Ctrl+Alt+J".into()),
        });
        assert_eq!(owner(&config, "Ctrl+Alt+J", new).as_deref(), Some("Convert to JPG"));
        assert_eq!(owner(&config, "Ctrl+Alt+J", Asking::Shortcut("Search")).as_deref(), Some("Convert to JPG"));
        assert_eq!(owner(&config, "Ctrl+Alt+J", Asking::Action(Some(0))), None);
    }

    #[test]
    fn every_fixed_chord_is_a_chord() {
        for (name, _, chords) in FIXED {
            for spec in chords {
                assert!(parse(spec).is_some(), "{name}: {spec}");
            }
        }
    }

    #[test]
    fn an_action_leaves_letters_and_arrows_alone() {
        let suits = |spec: &str| parse(spec).unwrap().suits_an_action();
        assert!(suits("Ctrl+J") && suits("Alt+Shift+J") && suits("Super+J") && suits("F7") && suits("Shift+F12"));
        assert!(!suits("J") && !suits("F") && !suits("Shift+J") && !suits("Space") && !suits("Shift+↓") && !suits("Shift+Del"));
    }

    #[test]
    fn normalizes_modifiers_and_special_keys_case_insensitively() {
        assert_eq!(normalize("shift + ctrl + k").as_deref(), Some("Ctrl+Shift+K"));
        assert_eq!(normalize("f12").as_deref(), Some("F12"));
        assert_eq!(normalize("F35").as_deref(), Some("F35"));
        assert_eq!(normalize("super+tab").as_deref(), Some("Super+Tab"));
        assert_eq!(normalize("meta+backspace").as_deref(), Some("Super+Backspace"));
        assert_eq!(normalize("ctrl+home").as_deref(), Some("Ctrl+Home"));
        assert_eq!(normalize("alt+end").as_deref(), Some("Alt+End"));
        assert_eq!(normalize("ctrl+up").as_deref(), Some("Ctrl+↑"));
        assert_eq!(normalize("space").as_deref(), Some("Space"));
        assert_eq!(normalize("Ctrl+[").as_deref(), Some("Ctrl+["));
        assert_eq!(normalize("Ctrl+,").as_deref(), Some("Ctrl+,"));
        assert_eq!(normalize("Ctrl++").as_deref(), Some("Ctrl++"));
    }

    #[test]
    fn rejects_invalid_or_incomplete_specs() {
        assert!(parse("").is_none());
        assert!(parse("Ctrl+").is_none());
        assert!(parse("banana").is_none());
        assert!(parse("Ctrl+A+B").is_none());
        assert!(parse("F0").is_none());
        assert!(parse("F36").is_none());
        assert!(parse("cmd+k").is_none());
    }

    #[test]
    fn keeps_super_distinct_from_ctrl_and_checks_exact_modifiers() {
        let ctrl_k = parse("Ctrl+K").unwrap();
        let super_k = parse("Super+K").unwrap();
        assert_ne!(ctrl_k, super_k);
        assert!(ctrl_k.matches_modifiers(true, false, false, false));
        assert!(!ctrl_k.matches_modifiers(true, true, false, false));
        assert!(!ctrl_k.matches_modifiers(false, false, false, true));
        assert!(super_k.matches_modifiers(false, false, false, true));
    }
}
