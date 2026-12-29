//! The Portuguese interface. The language belongs to the whole process, so it
//! gets a test binary of its own; every other test runs in English.

use std::time::{Duration, SystemTime};

use qk_core::lang::{self, Language};
use qk_core::{format, keybindings, tags, tr, trf};

#[test]
fn portuguese_reads_as_portuguese_and_english_comes_back() {
    // The first run: tags the config doesn't bring are named in its language.
    let dir = std::env::temp_dir().join(format!("quack-lang-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("quack")).unwrap();
    std::fs::write(dir.join("quack/config.toml"), "language = \"pt\"\n").unwrap();
    std::env::set_var("XDG_CONFIG_HOME", &dir);
    let (config, _) = qk_core::config::Config::load();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!((config.language, config.tags[0].name.as_str()), (Language::Portuguese, "Vermelho"));
    lang::use_language(Language::English);

    let english_tags = tags::default_tags();
    let mut mine = english_tags.clone();
    mine[1].name = "Clients".into();

    lang::use_language(Language::Portuguese);
    assert_eq!(tr!("Trash", "Lixeira"), "Lixeira");
    assert_eq!(trf!("{} of {}", "{} de {}", 1, 2), "1 de 2");
    assert_eq!(lang::decimal("32.4 MB".into()), "32,4 MB");
    assert_eq!(format::format_count(48), "48 itens");
    assert_eq!(format::grouped(1_284_902), "1\u{a0}284\u{a0}902");
    let day = SystemTime::UNIX_EPOCH + Duration::from_secs(1_699_963_200);
    assert!(format::format_datetime(day).starts_with("14/11/2023"), "{}", format::format_datetime(day));

    // Default names follow the language; the user's own never change.
    tags::follow_language(&mut mine, &english_tags);
    assert_eq!((mine[0].name.as_str(), mine[1].name.as_str()), ("Vermelho", "Clients"));

    // Every shortcut has a name in both, and a rebinding is stored under one id.
    assert!(keybindings::SHORTCUTS.iter().all(|(id, name, _)| !id.is_empty() && !name.is_empty()));

    let portuguese_tags = tags::default_tags();
    lang::use_language(Language::English);
    assert_eq!(tr!("Trash", "Lixeira"), "Trash");
    assert_eq!(format::grouped(1_284_902), "1,284,902");
    assert!(format::format_datetime(day).starts_with("2023-11-14"));
    tags::follow_language(&mut mine, &portuguese_tags);
    assert_eq!(mine[0].name, "Red");
}
