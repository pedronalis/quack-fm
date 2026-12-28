use super::*;
use std::os::unix::ffi::OsStringExt;
use std::sync::atomic::{AtomicU64, Ordering};
fn app(exec: &str) -> DesktopApp {
    DesktopApp {
        id: "editor.desktop".into(),
        name: "Editor de texto".into(),
        exec: exec.into(),
        icon: Some("editor".into()),
        mimes: vec!["text/plain".into()],
        terminal: false,
        file_manager: false,
        no_display: false,
    }
}
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "quack-apps-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[test]
fn exec_expands_paths_without_loss_or_shell_interpretation() {
    let paths = vec![
        PathBuf::from(OsString::from_vec(
            b"/tmp/a \xff;$(touch nope).txt".to_vec(),
        )),
        "/tmp/b.txt".into(),
    ];
    let (program, args) = command_for(&app("editor --new %F"), &paths).unwrap();
    assert_eq!(program, "editor");
    assert_eq!(
        args,
        vec![
            OsString::from("--new"),
            paths[0].as_os_str().into(),
            paths[1].as_os_str().into()
        ]
    );
    let (_, args) = command_for(&app("editor %U"), &paths).unwrap();
    assert_eq!(
        args,
        paths
            .iter()
            .map(|p| OsString::from(crate::paths::path_to_uri(p)))
            .collect::<Vec<_>>()
    );
    for code in ["%f", "%u"] {
        let (_, args) = command_for(&app(&format!("editor {code}")), &paths).unwrap();
        assert_eq!(args.len(), 1);
    }
}
#[test]
fn exec_quotes_metadata_percent_and_deprecated_codes() {
    let (_, args) = command_for(
        &app(r#""/opt/My Editor/bin/editor" "a b" %i %c %% %d %D %n %N %v %m"#),
        &[],
    )
    .unwrap();
    assert_eq!(
        args,
        ["a b", "--icon", "editor", "Editor de texto", "%"].map(OsString::from)
    );
    for exec in [
        "editor %Z",
        "editor %F %u",
        "editor prefix%F",
        "editor \"unterminated",
        "editor 'shell quoting'",
        "editor $HOME",
        "editor ; touch /tmp/no",
        "",
    ] {
        assert!(command_for(&app(exec), &[]).is_none(), "{exec}");
    }
}
#[test]
fn default_roundtrip_preserves_unknown_lines_comments_and_other_sections() {
    let f = Fixture::new();
    let path = f.0.join("mimeapps.list");
    let before = "# comentário\n[Default Applications]\nimage/png = old.desktop;\ntext/plain=keep.desktop;\n# unknown\nX-Custom=stay\n\n[Added Associations]\nimage/png=other.desktop;\n[Unknown]\nabc=123";
    std::fs::write(&path, before).unwrap();
    set_default_at(&path, "image/png", "new.desktop").unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        after,
        before.replace("image/png = old.desktop;", "image/png=new.desktop;")
    );
    assert_eq!(
        list_entries(&after, "Default Applications", "image/png"),
        ["new.desktop"]
    );
    set_default_at(&path, "image/png", "new.desktop").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), after);
}
#[test]
fn default_creates_missing_section_and_rejects_line_injection() {
    let f = Fixture::new();
    let path = f.0.join("config/mimeapps.list");
    set_default_at(&path, "text/plain", "editor.desktop").unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "[Default Applications]\ntext/plain=editor.desktop;\n"
    );
    for (mime, id) in [
        ("text/plain\nimage/png", "editor.desktop"),
        ("text/plain", "bad;other.desktop"),
        ("text/plain", "../bad.desktop"),
    ] {
        assert!(set_default_at(&path, mime, id).is_err());
    }
}

#[test]
fn catalog_masks_hidden_ids_recurses_and_rejects_invalid_exec() {
    let f = Fixture::new();
    let user = f.0.join("user");
    let system = f.0.join("system");
    std::fs::create_dir_all(user.join("nested")).unwrap();
    std::fs::create_dir_all(&system).unwrap();
    let entry =
        "[Desktop Entry]\nType=Application\nName=Editor\nExec=editor %F\nMimeType=text/plain;\n";
    std::fs::write(system.join("hidden.desktop"), entry).unwrap();
    std::fs::write(user.join("hidden.desktop"), format!("{entry}Hidden=true\n")).unwrap();
    std::fs::write(
        user.join("quiet.desktop"),
        format!("{entry}NoDisplay=true\n"),
    )
    .unwrap();
    std::fs::write(
        user.join("broken.desktop"),
        entry.replace("editor %F", "editor %Z"),
    )
    .unwrap();
    std::fs::write(
        user.join("missing.desktop"),
        format!("{entry}TryExec=/nonexistent/quack-test\n"),
    )
    .unwrap();
    std::fs::write(user.join("nested/editor.desktop"), entry).unwrap();
    std::fs::write(system.join("other.desktop"), entry).unwrap();
    let apps: Vec<_> = catalog(&[user, system])
        .into_iter()
        .filter(|a| !a.no_display)
        .collect();
    assert_eq!(
        apps.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
        ["nested-editor.desktop", "other.desktop"]
    );
}
#[test]
fn associations_order_default_added_declared_and_exclude_removed() {
    let apps = ["declared", "removed", "added", "default"].map(|id| DesktopApp {
        id: format!("{id}.desktop"),
        ..app("editor %F")
    });
    let lists = vec!["[Default Applications]\ntext/plain=missing.desktop;default.desktop;\n[Added Associations]\ntext/plain=added.desktop;removed.desktop;\n[Removed Associations]\ntext/plain=removed.desktop;\n".into()];
    let result = associated(&apps, &lists, &["text/plain".into()]);
    assert_eq!(
        result.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
        ["default.desktop", "added.desktop", "declared.desktop"]
    );
}
#[test]
fn exec_k_icon_empty_and_expansion_is_not_recursive() {
    let mut a = app("editor %k %i %c %f");
    a.name = "Name %F".into();
    a.icon = None;
    let path = PathBuf::from("/tmp/100%F.txt");
    let (_, args) = expand_command(
        &a,
        std::slice::from_ref(&path),
        Some(Path::new("/apps/editor.desktop")),
    )
    .unwrap();
    assert_eq!(
        args,
        [
            OsString::from("/apps/editor.desktop"),
            "Name %F".into(),
            path.into_os_string()
        ]
    );
    let (_, args) = command_for(&app(r#"editor "a \\"quoted\\" \\$HOME" "" %%"#), &[]).unwrap();
    assert_eq!(args, ["a \"quoted\" $HOME", "", "%"].map(OsString::from));
}
#[test]
fn defaults_preserve_crlf_insert_in_the_right_section_and_serialize_writers() {
    let f = Fixture::new();
    let path = f.0.join("mimeapps.list");
    std::fs::write(
        &path,
        "# keep\r\n[Default Applications]\r\ntext/html=browser.desktop;\r\n[Other]\r\nx=y\r\n",
    )
    .unwrap();
    let threads: Vec<_> = ["text/plain", "image/png"]
        .into_iter()
        .map(|mime| {
            let p = path.clone();
            std::thread::spawn(move || set_default_at(&p, mime, "editor.desktop").unwrap())
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let text = std::fs::read_to_string(&path).unwrap();
    for mime in ["text/plain", "image/png"] {
        assert_eq!(
            list_entries(&text, "Default Applications", mime),
            ["editor.desktop"]
        );
    }
    assert!(text.ends_with("[Other]\r\nx=y\r\n"));
    assert_eq!(text.matches("\r\n").count(), text.matches('\n').count());
    let link = f.0.join("link");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(set_default_at(&link, "text/plain", "other.desktop").is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn only_the_first_valid_default_precedes_added_associations() {
    let apps = ["fallback", "added", "default"].map(|id| DesktopApp {
        id: format!("{id}.desktop"),
        ..app("editor %F")
    });
    let lists = vec!["[Default Applications]\ntext/plain=missing.desktop;default.desktop;fallback.desktop;\n[Added Associations]\ntext/plain=added.desktop;\n".into()];
    let result = associated(&apps, &lists, &["text/plain".into()]);
    assert_eq!(
        result.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
        ["default.desktop", "added.desktop", "fallback.desktop"]
    );
}

#[test]
fn main_desktop_entry_name_does_not_come_from_an_action() {
    let entry = "[Desktop Action new]\nName=Nova janela\n[Desktop Entry]\nType=Application\nName=Krita\nExec=krita %F\n[Desktop Action other]\nName=Other\n";
    assert_eq!(parse_desktop("krita.desktop", entry).unwrap().name, "Krita");
}

#[test]
fn percent_literals_do_not_make_a_single_file_launcher() {
    assert!(!single_file(&app("editor %%f %F")));
    assert!(single_file(&app("editor --path=%f")));
    assert!(single_file(&app("editor %u")));
}

#[test]
fn nodisplay_stays_hidden_in_catalog_but_resolves_as_explicit_default() {
    let f = Fixture::new();
    let dir = f.0.join("apps");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("hidden-default.desktop"),
        "[Desktop Entry]\nType=Application\nName=Hidden\nExec=editor %F\nMimeType= text/plain ; \nNoDisplay=true\nTryExec=sh\\s-c\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("plain-hidden.desktop"),
        "[Desktop Entry]\nType=Application\nName=Quiet\nExec=editor\nMimeType= text/plain ; \nNoDisplay=true\n",
    )
    .unwrap();
    let all = catalog(&[dir]);
    let quiet = all.iter().find(|a| a.id == "plain-hidden.desktop").unwrap();
    assert!(quiet.no_display);
    assert_eq!(quiet.mimes, vec!["text/plain"]);
    let lists = vec!["[Default Applications]\ntext/plain=plain-hidden.desktop;\n".to_string()];
    let res = associated(&all, &lists, &["text/plain".into()]);
    assert_eq!(res.first().map(|a| a.id.as_str()), Some("plain-hidden.desktop"));
    let (_, args) = expand_command(quiet, &[PathBuf::from("/tmp/x.txt")], None).unwrap();
    assert_eq!(args, vec![OsString::from("/tmp/x.txt")]);
}

#[test]
fn set_default_clears_removed_associations() {
    let f = Fixture::new();
    let path = f.0.join("mimeapps.list");
    std::fs::write(
        &path,
        "[Removed Associations]\ntext/plain=editor.desktop;other.desktop;\n",
    )
    .unwrap();
    set_default_at(&path, "text/plain", "editor.desktop").unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(list_entries(&after, "Default Applications", "text/plain"), ["editor.desktop"]);
    assert_eq!(list_entries(&after, "Removed Associations", "text/plain"), ["other.desktop"]);
}
