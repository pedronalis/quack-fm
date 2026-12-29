use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;


use qk_core::{
    Config, ConflictPolicy, Entry, ListColumn,
    OpRequest,
};
use qk_ui::{
    ConflictDecision, ConflictDialogView, ViewMode,
};

use crate::service::OpHandle;

use super::navigation::*;
use super::ops::*;
use super::state::*;

#[cfg(test)]
mod conflict_and_op_tests {
    use super::*;

    #[test]
    fn a_folder_has_one_spelling() {
        assert_eq!(lexical_absolute(Path::new("/home/a/Fotos/../x/./y")), Some(PathBuf::from("/home/a/x/y")));
        assert_eq!(lexical_absolute(Path::new("Fotos")), None);
    }

    fn dialog(sources: &[&str]) -> ConflictDialogView {
        let conflicts = sources
            .iter()
            .map(|s| qk_core::Conflict::between(Path::new(s), &Path::new("/dest").join(s.trim_start_matches('/'))))
            .collect();
        ConflictDialogView::new(conflicts, "Copying")
    }

    fn copy(sources: &[&str]) -> OpRequest {
        OpRequest::Copy { sources: sources.iter().map(PathBuf::from).collect(), dest_dir: "/dest".into() }
    }

    #[test]
    fn one_answer_for_all_keeps_the_request_whole() {
        let mut view = dialog(&["/a", "/b"]);
        assert!(view.answer(ConflictDecision::Replace));
        let runs = split_by_decision(copy(&["/a", "/b", "/c"]), &view);
        assert_eq!(runs, vec![(copy(&["/a", "/b", "/c"]), ConflictPolicy::Replace)]);
    }

    #[test]
    fn answers_item_by_item_split_the_request() {
        let mut view = dialog(&["/a", "/b"]);
        view.apply_all = false;
        assert!(!view.answer(ConflictDecision::KeepBoth));
        assert_eq!(view.shown().map(|c| c.source.clone()), Some(PathBuf::from("/b")));
        assert!(view.answer(ConflictDecision::Skip));
        let runs = split_by_decision(copy(&["/a", "/b", "/c"]), &view);
        assert_eq!(
            runs,
            vec![(copy(&["/a", "/c"]), ConflictPolicy::KeepBoth), (copy(&["/b"]), ConflictPolicy::Skip)]
        );
    }

    #[test]
    fn the_toast_says_what_was_done() {
        let trash = OpRequest::Trash { paths: vec![PathBuf::from("/a"), PathBuf::from("/b")] };
        assert_eq!(done_text(&trash, 2).as_deref(), Some("2 items moved to Trash"));
        let copy = OpRequest::Copy { sources: vec![PathBuf::from("/a")], dest_dir: PathBuf::from("/m/Backup") };
        assert_eq!(done_text(&copy, 1).as_deref(), Some("1 item copied to Backup"));
        assert_eq!(done_text(&OpRequest::CreateDir { parent: PathBuf::from("/"), name: "x".into() }, 1), None);
    }

    #[test]
    fn a_copy_with_its_check_takes_two_rows_until_cancelled() {
        let handle = |verify| OpHandle {
            id: 7,
            cancel: Arc::new(AtomicBool::new(false)),
            verify: Arc::new(AtomicBool::new(verify)),
        };
        let mut op = RunningOp::new(handle(true), &copy(&["/a"]), true);
        assert_eq!(op.rows().count(), 2);
        op.verifying = false;
        assert_eq!(op.rows().count(), 1);
        op.cancelled = true;
        assert_eq!(op.rows().count(), 0);
        let trash = OpRequest::Trash { paths: vec![PathBuf::from("/a")] };
        assert_eq!(RunningOp::new(handle(true), &trash, true).rows().count(), 1);
    }
}

#[cfg(test)]
mod navigation_tests {
    use super::*;

    fn request(tab: &Tab, id: u64, path: &str, intent: PathIntent) -> PendingPath {
        PendingPath { id, tab: tab.id, path: path.into(), intent, navigation_id: tab.columns.navigation_id() }
    }

    #[test]
    fn reload_preserves_pending_navigation_open_and_terminal() {
        for intent in [PathIntent::Navigate, PathIntent::Open, PathIntent::Terminal] {
            let mut tab = Tab::new("/a/b/c".into(), false);
            let mut pending = Some(request(&tab, 7, "/a/b", intent));
            let previous_gen = tab.columns.stack.last().unwrap().gen;
            tab.reload(true);
            assert_ne!(tab.columns.stack.last().unwrap().gen, previous_gen);
            let pending = PendingPath::take_response(&mut pending, 7, &tab)
                .expect("reload must not discard a user request");
            if matches!(pending.intent, PathIntent::Navigate | PathIntent::Open) {
                tab.columns.navigate_from(None, pending.path);
                assert_eq!(tab.columns.focus_dir(), Path::new("/a/b"));
            }
        }
    }

    #[test]
    fn late_path_checks_cannot_navigate_a_different_tab_or_request() {
        let tab = Tab::new("/a".into(), false);
        let other = Tab::new("/b".into(), false);
        let mut pending = Some(request(&tab, 8, "/new", PathIntent::Navigate));
        assert!(PendingPath::take_response(&mut pending, 7, &tab).is_none());
        assert!(pending.is_some(), "an old response must preserve the latest request");
        assert!(PendingPath::take_response(&mut pending, 8, &other).is_none());
        let mut pending = Some(request(&tab, 9, "/latest", PathIntent::Navigate));
        assert!(PendingPath::take_response(&mut pending, 9, &tab).is_some());
        assert!(pending.is_none());
    }

    #[test]
    fn two_parent_requests_before_response_climb_two_levels() {
        let tab = Tab::new("/a/b/c".into(), false);
        let first = tab.parent_target(None).unwrap();
        assert_eq!(first, Path::new("/a/b"));
        let pending = request(&tab, 7, first.to_str().unwrap(), PathIntent::Navigate);
        let second = tab.parent_target(Some(&pending)).unwrap();
        assert_eq!(second, Path::new("/a"));
        let pending = request(&tab, 8, second.to_str().unwrap(), PathIntent::Navigate);
        assert!(!pending.applies(7, &tab));
        assert!(pending.applies(8, &tab));
    }

    #[test]
    fn synchronous_navigation_rejects_a_slow_path_check() {
        for intent in [PathIntent::Navigate, PathIntent::Open, PathIntent::Terminal] {
            let mut tab = Tab::new("/a".into(), false);
            let mut pending = Some(request(&tab, 7, "/slow", intent));
            tab.columns.navigate_from(None, "/newer".into());
            assert!(PendingPath::take_response(&mut pending, 7, &tab).is_none(),
                "a newer synchronous navigation must discard the delayed response");
            assert_eq!(tab.columns.focus_dir(), Path::new("/newer"));
        }
    }

    #[test]
    fn expanding_a_column_rejects_a_slow_path_check() {
        let mut tab = Tab::new("/a".into(), false);
        tab.columns.stack[0].set_entries(Arc::new(vec![Entry::new(
            "child".into(), "/a/child".into(), qk_core::EntryKind::Dir,
        )]));
        tab.columns.stack[0].selected = Some(0);
        let mut pending = Some(request(&tab, 7, "/slow", PathIntent::Navigate));
        assert_eq!(tab.columns.expand_selection(), Some("/a/child".into()));
        assert!(PendingPath::take_response(&mut pending, 7, &tab).is_none(),
            "Right must discard a delayed navigation");
    }

    #[test]
    fn leaving_a_column_rejects_a_slow_path_check() {
        for intent in [PathIntent::Navigate, PathIntent::Open, PathIntent::Terminal] {
            let mut tab = Tab::new("/a".into(), false);
            tab.columns.navigate_from(Some(Path::new("/a")), "/a/b/c".into());
            let mut pending = Some(request(&tab, 7, "/slow", intent));
            assert!(tab.columns.collapse());
            assert!(PendingPath::take_response(&mut pending, 7, &tab).is_none());
            assert_eq!(tab.columns.focus_dir(), Path::new("/a/b"));
        }
    }

    #[test]
    fn clicking_an_ancestor_rejects_a_slow_path_check() {
        let mut tab = Tab::new("/a".into(), false);
        tab.columns.navigate_from(Some(Path::new("/a")), "/a/b/c".into());
        let mut pending = Some(request(&tab, 7, "/slow", PathIntent::Navigate));
        // Column clicks, including modified clicks and marquee starts, focus
        // the clicked ancestor before reporting their action to the app.
        tab.columns.truncate_after(0);
        assert!(PendingPath::take_response(&mut pending, 7, &tab).is_none());
        assert_eq!(tab.columns.focus_dir(), Path::new("/a"));
    }

    #[test]
    fn returning_to_the_same_folder_does_not_revive_a_path_check() {
        let mut tab = Tab::new("/a".into(), false);
        let mut pending = Some(request(&tab, 7, "/slow", PathIntent::Navigate));
        tab.columns.navigate("/b".into());
        tab.columns.navigate("/a".into());
        assert!(PendingPath::take_response(&mut pending, 7, &tab).is_none());
    }

    #[test]
    fn parent_ignores_a_navigation_invalidated_by_a_column_click() {
        let mut tab = Tab::new("/a/b".into(), false);
        let pending = request(&tab, 7, "/elsewhere/slow", PathIntent::Navigate);
        tab.columns.navigate("/a/b".into());
        assert_eq!(tab.parent_target(Some(&pending)), Some("/a".into()));
    }

    #[test]
    fn opening_a_file_does_not_change_the_parent_target() {
        let tab = Tab::new("/a/b".into(), false);
        for intent in [PathIntent::Open, PathIntent::Terminal] {
            let pending = request(&tab, 7, "/elsewhere/file.txt", intent);
            assert_eq!(tab.parent_target(Some(&pending)), Some("/a".into()));
        }
    }

    #[test]
    fn parent_cancels_a_pending_file_open_when_ancestors_are_visible() {
        let mut tab = Tab::new("/a".into(), false);
        tab.columns.navigate_from(Some(Path::new("/a")), "/a/b/c".into());
        let mut pending = Some(request(&tab, 7, "/elsewhere/file.txt", PathIntent::Open));
        assert!(tab.pending_directory(pending.as_ref()).is_none());
        assert_eq!(tab.parent_target(pending.as_ref()), Some("/a/b".into()));
        assert!(tab.columns.collapse());
        assert!(PendingPath::take_response(&mut pending, 7, &tab).is_none());
        assert_eq!(tab.columns.focus_dir(), Path::new("/a/b"));
    }
}

#[cfg(test)]
mod reveal_tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn tab(names: Vec<std::ffi::OsString>) -> Tab {
        Tab::launched(
            crate::service::StartupTab {
                dir: "/d".into(),
                reveal: names,
                notice: None,
                uri: None,
                pinned: false,
                split: None,
            },
            Some(Path::new("/")),
            None,
            false,
        )
    }

    fn land(tab: &mut Tab, names: &[std::ffi::OsString]) {
        let index = tab.columns.stack.len() - 1;
        let dir = tab.columns.focus_dir();
        let entries = names.iter().map(|name| Entry::new(name.clone(), dir.join(name), qk_core::EntryKind::File)).collect();
        tab.columns.stack[index].set_entries(Arc::new(entries));
        tab.apply_reveal(index);
    }

    #[test]
    fn two_panes_trade_places_and_a_peek_at_the_other_puts_it_back() {
        let mut tab = tab(Vec::new());
        tab.toggle_split(false);
        tab.columns.navigate_from(Some(Path::new("/")), PathBuf::from("/d/a"));
        assert_eq!(tab.all_columns().count(), 2);
        assert_eq!(tab.with_other(|t| t.columns.focus_dir()), Some(PathBuf::from("/d")));
        assert_eq!(tab.columns.focus_dir(), PathBuf::from("/d/a"));
        tab.swap_panes();
        assert_eq!(tab.columns.focus_dir(), PathBuf::from("/d"));
        assert!(!tab.split.as_ref().unwrap().left_active);
        // Closing keeps the active pane.
        tab.toggle_split(false);
        assert!(tab.split.is_none() && tab.with_other(|_| ()).is_none());
        assert_eq!(tab.columns.focus_dir(), PathBuf::from("/d"));
    }

    #[test]
    fn all_requested_names_are_selected_after_listing_including_raw_bytes() {
        let raw = std::ffi::OsString::from_vec(b"raw-\xff".to_vec());
        let mut tab = tab(vec!["b".into(), raw.clone()]);
        assert_eq!(tab.columns.stack.last().unwrap().want.as_deref(), Some(std::ffi::OsStr::new("b")));
        // Ancestor listings must not consume the request for the final column.
        tab.columns.stack[0].set_entries(Arc::new(vec![]));
        tab.apply_reveal(0);
        assert!(tab.reveal.is_some());
        land(&mut tab, &["a".into(), raw, "b".into()]);
        assert_eq!(*tab.marked(), BTreeSet::from([1, 2]));
        assert_eq!(tab.columns.stack.last().unwrap().selected, Some(2));
        assert!(tab.reveal.is_none());
    }

    #[test]
    fn background_tabs_keep_pending_selection_and_navigation_cancels_it() {
        let mut first = tab(vec!["b".into()]);
        let mut behind = tab(vec!["c".into(), "b".into()]);
        land(&mut first, &["a".into(), "b".into()]);
        assert!(behind.reveal.is_some());
        land(&mut behind, &["a".into(), "b".into(), "c".into()]);
        assert_eq!(*behind.marked(), BTreeSet::from([1, 2]));
        let mut moved = tab(vec!["b".into(), "c".into()]);
        moved.columns.navigate("/elsewhere".into());
        land(&mut moved, &["b".into(), "c".into()]);
        assert!(moved.marked().is_empty());
        assert!(moved.reveal.is_none());
    }

    #[test]
    fn hidden_targets_are_read_without_changing_the_saved_preference() {
        let mut tab = tab(vec![".hidden".into()]);
        assert!(tab.columns.show_hidden);
        land(&mut tab, &[".hidden".into(), "a".into()]);
        assert_eq!(*tab.marked(), BTreeSet::from([0]));
    }

    #[test]
    fn a_removed_target_never_selects_an_unrelated_file() {
        let mut tab = tab(vec!["gone".into()]);
        land(&mut tab, &["a".into()]);
        assert!(tab.marked().is_empty());
    }
}

#[cfg(test)]
mod size_window_tests {
    use super::*;

    #[test]
    fn both_windows_keep_their_visible_folders_and_closing_one_drops_only_its_requests() {
        let first = vec![PathBuf::from("/a"), PathBuf::from("/shared")];
        let second = vec![PathBuf::from("/b"), PathBuf::from("/shared")];
        assert_eq!(visible_size_requests([first.as_slice(), second.as_slice()].into_iter()),
            vec![PathBuf::from("/a"), PathBuf::from("/shared"), PathBuf::from("/b")]);
        assert_eq!(visible_size_requests([second.as_slice()].into_iter()), second);
    }

    #[test]
    fn columns_walk_stays_in_columns_when_returning_to_tab() {
        let mut config = Config::default();
        config.remember_folder_view(Path::new("/root"), Some(qk_core::ViewKind::Columns), None);
        config.remember_folder_view(Path::new("/root/icons_sub"), Some(qk_core::ViewKind::Icons), None);

        let mut tab = Tab::new(PathBuf::from("/root"), false);
        let opened = tab.columns.opened_id();
        assert_eq!(effective_tab_view(&config, None, tab.columns_opened, opened, Path::new("/root")), ViewMode::Columns);
        tab.columns_opened = Some(opened);

        // Walking into `/root/icons_sub` keeps the same `opened_id`. Switching away
        // and coming back must preserve Columns instead of snapping to Icons.
        assert_eq!(
            effective_tab_view(&config, None, tab.columns_opened, opened, Path::new("/root/icons_sub")),
            ViewMode::Columns
        );

        // Navigating directly (e.g. sidebar/history) bumps `opened_id`, so the
        // subfolder's own Icons view applies.
        tab.columns.navigate_from(None, PathBuf::from("/root/icons_sub"));
        assert_eq!(
            effective_tab_view(&config, None, tab.columns_opened, tab.columns.opened_id(), Path::new("/root/icons_sub")),
            ViewMode::Icons
        );
    }

    #[test]
    fn verify_copies_setting_gates_copy_move_and_duplicate() {
        let copy_req = OpRequest::Copy { sources: vec![PathBuf::from("/a")], dest_dir: PathBuf::from("/b") };
        let move_req = OpRequest::Move { sources: vec![PathBuf::from("/a")], dest_dir: PathBuf::from("/b") };
        let dup_req = OpRequest::Duplicate { paths: vec![PathBuf::from("/a")] };
        let trash_req = OpRequest::Trash { paths: vec![PathBuf::from("/a")] };
        let mut config = Config::default();
        assert!(!config.verify_copies);
        let check = |cfg: &Config, req: &OpRequest| {
            cfg.verify_copies
                && matches!(req, OpRequest::Copy { .. } | OpRequest::Move { .. } | OpRequest::Duplicate { .. })
        };
        assert!(!check(&config, &copy_req));
        config.verify_copies = true;
        assert!(check(&config, &copy_req));
        assert!(check(&config, &move_req));
        assert!(check(&config, &dup_req));
        assert!(!check(&config, &trash_req));
    }

    #[test]
    fn launched_tab_restores_pin_split_and_clamps_ratio() {
        let start = crate::service::StartupTab {
            dir: PathBuf::from("/left"),
            reveal: Vec::new(),
            notice: None,
            uri: None,
            pinned: true,
            split: Some(qk_core::session::SplitSession {
                other_dir: PathBuf::from("/right"),
                right_active: true,
                ratio: 0.95,
            }),
        };
        let tab = Tab::launched(start, Some(Path::new("/")), Some(Path::new("/")), false);
        assert!(tab.pinned);
        assert_eq!(tab.columns.focus_dir(), PathBuf::from("/left"));
        let split = tab.split.expect("split restored");
        assert!(!split.left_active);
        assert_eq!(split.other.columns.focus_dir(), PathBuf::from("/right"));
        assert!((split.ratio - 0.75).abs() < f32::EPSILON);
    }

    #[test]
    fn swap_panes_keeps_view_columns_and_widths_independent() {
        let mut tab = Tab::new(PathBuf::from("/left"), false);
        tab.pane_view = Some(ViewMode::Icons);
        tab.pane_columns = Some(vec![ListColumn::Size]);
        tab.pane_widths.insert(ListColumn::Size, 120);
        tab.toggle_split(false);
        tab.pane_view = Some(ViewMode::List);
        tab.pane_widths.insert(ListColumn::Size, 200);
        tab.swap_panes();
        assert_eq!(tab.pane_view, Some(ViewMode::Icons));
        assert_eq!(tab.pane_widths.get(&ListColumn::Size), Some(&120));
        tab.swap_panes();
        assert_eq!(tab.pane_view, Some(ViewMode::List));
        assert_eq!(tab.pane_widths.get(&ListColumn::Size), Some(&200));
    }
}

#[cfg(test)]
mod letter_tests {
    use super::super::input::arrows_for_letters;
    use egui::{Event, Key, Modifiers};

    fn press(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers }
    }

    fn after(mut events: Vec<Event>, previewing: bool) -> Vec<Event> {
        arrows_for_letters(&mut events, previewing);
        events
    }

    #[test]
    fn letters_become_arrows_and_keep_shift() {
        for (letter, arrow) in [(Key::H, Key::ArrowLeft), (Key::J, Key::ArrowDown), (Key::K, Key::ArrowUp), (Key::L, Key::ArrowRight)] {
            assert_eq!(after(vec![press(letter, Modifiers::NONE), Event::Text(letter.name().to_lowercase())], false), [press(arrow, Modifiers::NONE)]);
            assert_eq!(after(vec![press(letter, Modifiers::SHIFT), Event::Text(letter.name().into())], false), [press(arrow, Modifiers::SHIFT)]);
        }
    }

    #[test]
    fn shortcuts_other_letters_and_the_preview_loop_stay() {
        let ctrl_l = vec![press(Key::L, Modifiers::CTRL)];
        assert_eq!(after(ctrl_l.clone(), false), ctrl_l);
        let other = vec![press(Key::G, Modifiers::NONE), Event::Text("g".into()), Event::Text("ç".into())];
        assert_eq!(after(other.clone(), false), other);
        let looping = vec![press(Key::L, Modifiers::NONE), Event::Text("l".into())];
        assert_eq!(after(looping.clone(), true), looping);
    }
}

/// A chord leaves the frame's events when it is taken, tells a held key from a
/// press, and wants its modifiers exactly.
#[test]
fn a_chord_is_taken_once_and_only_with_its_own_modifiers() {
    use super::input::take_chord;
    let key = |modifiers, pressed| egui::Event::Key { key: egui::Key::J, physical_key: None, pressed, repeat: false, modifiers };
    let (ctrl_alt, ctrl) = (egui::Modifiers::CTRL | egui::Modifiers::ALT, egui::Modifiers::CTRL);
    let chord = qk_core::keybindings::parse("Ctrl+Alt+J").unwrap();
    let ctx = egui::Context::default();
    // egui marks a second press without a release between them as a repeat.
    let events = vec![key(ctrl, true), key(ctrl, false), key(ctrl_alt, true), key(ctrl_alt, true)];
    let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
        assert_eq!(take_chord(ui.ctx(), &chord, egui::Key::J), Some(false));
        assert_eq!(take_chord(ui.ctx(), &chord, egui::Key::J), Some(true));
        assert_eq!(take_chord(ui.ctx(), &chord, egui::Key::J), None);
        assert_eq!(ui.ctx().input(|i| i.events.len()), 2, "Ctrl+J is another chord");
    });
    out.textures_delta.clear();
}

/// A cut is over when the clipboard stops showing it, not while the
/// compositor still reports what was there before.
#[test]
fn a_cut_lasts_until_something_else_is_copied() {
    use super::state::PendingCut;
    let cut = || PendingCut { paths: Default::default(), events: 7, seen: false };
    let mut pending = cut();
    assert!(pending.holds(false, 7) && pending.holds(false, 8), "not announced yet");
    assert!(pending.holds(true, 8));
    assert!(!pending.holds(false, 9), "another program copied");
    assert!(!cut().holds(false, 9), "replaced before a frame saw it");
    let marks = |cut| crate::clipboard::path_items(&["/a".into()], cut).iter().any(|(mime, _)| mime == crate::clipboard::CUT_MARK);
    assert!(marks(true) && !marks(false));
}
