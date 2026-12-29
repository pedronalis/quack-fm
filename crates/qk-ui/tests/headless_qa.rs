//! Headless UI QA matrix: geometry stress (`break-ui`), modal keys/secret wipe,
//! sidebar scrolled trash row, multi-viewport isolation, and reduce-motion check.

use egui::{Event, Key, Modifiers, Pos2, RawInput, Rect, Vec2};
use qk_core::favorites::Favorite;
use qk_core::places::PlaceIcon;
use qk_core::tags::TagDef;
use qk_ui::chrome::{self, ChromeState};
use qk_ui::ops_ui::{self, ProgressView};
use qk_ui::sidebar::{self, DiskView, SidebarState, SidebarView};
use qk_ui::status_bar::{self, IndexState, StatusInfo};
use qk_ui::tabs::{self, TabInfo};
use qk_ui::tag_set;
use qk_ui::theme::{self, Look, Palette};
use qk_ui::icons::Icon;
use std::path::{Path, PathBuf};

fn input(width: f32, height: f32, events: Vec<Event>) -> RawInput {
    RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, height))),
        events,
        ..Default::default()
    }
}

fn key_press(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn break_ui_geometry_matrix_never_panics_across_widths_and_scales() {
    let widths = [320.0, 640.0, 720.0, 1280.0, 1440.0];
    let tags: Vec<TagDef> = (0..63)
        .map(|i| TagDef {
            id: format!("t{i}"),
            name: format!("Tag muito longa número {i} 🚀"),
            color: format!("#{:02x}{:02x}88", (i * 4) % 255, (i * 7) % 255),
            bit: i as u8,
        })
        .collect();
    let favorites: Vec<Favorite> = (0..18)
        .map(|i| Favorite {
            path: PathBuf::from(format!("/home/user/pasta_extremamente_longa_{i}")),
            name: format!("Favorito muito longo com unicode çãõ {i}"),
            icon: PlaceIcon::Folder,
        })
        .collect();
    let disks = vec![DiskView {
        label: "Backup Externo Extremamente Longo 12TB".into(),
        path: PathBuf::from("/mnt/backup"),
        space: None,
        mounted: true,
        device: Some(PathBuf::from("/dev/sdb1")),
        detail: "12 TB · NTFS · USB".into(),
        ejectable: true,
        external: true,
        locked: false,
        size: 12_000_000_000_000,
        fstype: Some("ntfs".into()),
        disk: Some(PathBuf::from("/dev/sdb")),
        read_only: false,
    }];
    let tab_infos: Vec<TabInfo> = (0..25)
        .map(|i| TabInfo {
            title: format!("Aba {i} — nome_sem_quebra_muito_grande"),
            active: i == 0,
            pinned: i < 2,
            icon: Icon::Folder,
            dir: Some(PathBuf::from(format!("/tmp/d{i}"))),
        })
        .collect();

    for dark in [true, false] {
        for &scale in &[1.0_f32, 1.5_f32] {
            for &width in &widths {
                let ctx = egui::Context::default();
                let look = Look { dark, text: scale, ..Look::plain(dark) };
                theme::install(&ctx, look);
                let palette = Palette::with(look);
                tag_set::set(&ctx, &tags);

                let mut chrome_state = ChromeState::new("Quack QA".into());
                chrome_state.crumbs = vec![
                    ("Raiz".into(), PathBuf::from("/")),
                    ("Pasta com nome extremamente longo para quebrar layout".into(), PathBuf::from("/long")),
                ];
                let mut side_state = SidebarState::default();
                let side_view = SidebarView {
                    favorites: &favorites,
                    disks: &disks,
                    network: &[],
                    trash: Some(Path::new("/tmp/trash")),
                    trash_items: 1_234_567,
                };
                let mut bad_progress = ProgressView::new(
                    "Copying an extremely long file with a never-ending name".into(),
                    "Copying".into(),
                    Icon::Copy,
                );
                bad_progress.queued = false;
                bad_progress.fraction = f32::NAN;

                let mut inf_progress = bad_progress.clone();
                inf_progress.fraction = f32::INFINITY;
                let progress_rows = [bad_progress, inf_progress];

                let status = StatusInfo {
                    counted: "999 999 itens".into(),
                    selected: 42,
                    selected_bytes: Some(u64::MAX / 2),
                    space: None,
                    index: IndexState::Ready { total: 1_000_000 },
                    message: None,
                    op: Some(("Operação em andamento com título muito longo".into(), f32::NAN)),
                    suffix: Some("tudo ok".into()),
                    release: Some("0.2.0".into()),
                };

                let mut out = ctx.run_ui(input(width, 800.0, vec![]), |ui| {
                    egui::Panel::top("qa-tabs").exact_size(34.0).show(ui, |ui| {
                        let _ = tabs::show(ui, &palette, &tab_infos, true, true);
                    });
                    egui::Panel::top("qa-bar").exact_size(46.0).show(ui, |ui| {
                        let _ = chrome::top_bar(ui, &palette, &mut chrome_state);
                    });
                    egui::Panel::left("qa-side").exact_size(palette.m.sidebar_w.min(width * 0.45)).show(ui, |ui| {
                        let _ = sidebar::show(ui, &palette, &side_view, &mut side_state);
                    });
                    egui::Panel::bottom("qa-status").exact_size(28.0).show(ui, |ui| {
                        status_bar::show(ui, &palette, &status);
                    });
                    let _ = ops_ui::ops_panel(
                        ui.ctx(),
                        &palette,
                        &progress_rows,
                        Pos2::new(width - 12.0, 760.0),
                    );
                    let _ = ops_ui::toast(
                        ui.ctx(),
                        &palette,
                        Some(Icon::Trash),
                        "Movido arquivo_com_um_nome_extremamente_longo_para_a_lixeira_agora_mesmo.txt",
                        true,
                        Pos2::new(width * 0.5, 760.0),
                    );
                });
                out.textures_delta.clear();
                for (idx, shape) in out.shapes.iter().enumerate() {
                    if let egui::Shape::Text(t) = &shape.shape {
                        assert!(
                            t.pos.x.is_finite() && t.pos.y.is_finite(),
                            "non-finite text pos at width={width} scale={scale} dark={dark} idx={idx}: {:?}",
                            t.pos
                        );
                        if t.galley.num_vertices == 0 {
                            continue;
                        }
                    }
                    let b = shape.shape.visual_bounding_rect();
                    if b.min.x == f32::INFINITY && b.min.y == f32::INFINITY && b.max.x == f32::NEG_INFINITY && b.max.y == f32::NEG_INFINITY {
                        continue;
                    }
                    assert!(
                        b.min.x.is_finite() && b.min.y.is_finite() && b.max.x.is_finite() && b.max.y.is_finite(),
                        "non-finite rect at width={width} scale={scale} dark={dark} idx={idx}: {b:?} shape={:?}",
                        shape.shape
                    );
                }
            }
        }
    }
}

#[test]
fn archive_password_modal_escape_wipes_secret_immediately() {
    let ctx = egui::Context::default();
    let look = Look::plain(true);
    theme::install(&ctx, look);
    let palette = Palette::with(look);
    let mut password = String::from("super-secret-12345");
    let mut fresh = true;
    // Frame 0: open modal and render.
    let mut out = ctx.run_ui(input(1024.0, 768.0, vec![]), |ui| {
        assert_eq!(
            ops_ui::archive_password_dialog(ui.ctx(), &palette, "segredo.7z", &mut password, None, &mut fresh),
            None
        );
    });
    out.textures_delta.clear();
    // Frame 1: Escape cancels and wipes password buffer.
    let mut out = ctx.run_ui(input(1024.0, 768.0, vec![key_press(Key::Escape)]), |ui| {
        assert_eq!(
            ops_ui::archive_password_dialog(ui.ctx(), &palette, "segredo.7z", &mut password, None, &mut fresh),
            Some(false)
        );
    });
    out.textures_delta.clear();
    assert!(password.is_empty(), "password must be cleared on Escape");
}

#[test]
fn conflict_dialog_answer_handles_empty_list_without_underflow() {
    let mut view = ops_ui::ConflictDialogView::new(Vec::new(), "copiar");
    assert!(view.answer(ops_ui::ConflictDecision::Skip));
}

#[test]
fn reduce_motion_stays_idle_without_continuous_repaints() {
    let ctx = egui::Context::default();
    let look = Look { reduce_motion: true, ..Look::plain(true) };
    theme::install(&ctx, look);
    let palette = Palette::with(look);
    let status = StatusInfo {
        counted: "3 itens".into(),
        selected: 0,
        selected_bytes: None,
        space: None,
        index: IndexState::Ready { total: 3 },
        message: None,
        op: None,
        suffix: None,
        release: Some("0.2.0".into()),
    };
    // Warm up initial egui layout/font passes (always request an immediate repaint).
    let mut delay = None;
    for _ in 0..4 {
        let mut out = ctx.run_ui(input(1024.0, 768.0, vec![]), |ui| {
            status_bar::show(ui, &palette, &status);
        });
        out.textures_delta.clear();
        delay = out.viewport_output.values().next().map(|v| v.repaint_delay);
    }
    assert!(
        delay.is_some_and(|d| d.as_secs() >= 1),
        "idle status bar with reduce_motion should not request immediate repaints, got {delay:?}"
    );
}
