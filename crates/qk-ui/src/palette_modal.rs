//! Fuzzy Command Palette (`Ctrl+Shift+P`), a monochrome modal.

use egui::{CornerRadius, Id, Key, Rect, Role, Sense, Stroke, StrokeKind, TextEdit, WidgetInfo, pos2, vec2};

use crate::deco;
use crate::theme::Palette;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteCommand {
    pub id: String,
    pub label: String,
    pub shortcut: String,
}

pub struct PaletteState {
    pub query: String,
    pub selected: usize,
    fresh: bool,
}

impl Default for PaletteState {
    fn default() -> Self {
        Self::new()
    }
}

impl PaletteState {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            selected: 0,
            fresh: true,
        }
    }
}

pub enum PaletteAction {
    Run(String),
    Close,
}

/// Case-insensitive subsequence match with prefix/word-start bonus.
pub fn filter_commands<'a>(commands: &'a [PaletteCommand], query: &str) -> Vec<&'a PaletteCommand> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return commands.iter().collect();
    }
    let mut scored: Vec<(i32, usize, &'a PaletteCommand)> = commands
        .iter()
        .enumerate()
        .filter_map(|(idx, cmd)| {
            fuzzy_score(&cmd.label.to_lowercase(), &q).map(|score| (score, idx, cmd))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, cmd)| cmd).collect()
}

fn fuzzy_score(haystack: &str, needle: &str) -> Option<i32> {
    if haystack.starts_with(needle) {
        return Some(1000 - haystack.len() as i32);
    }
    if let Some(pos) = haystack.find(needle) {
        return Some(500 - pos as i32);
    }
    let mut score = 0i32;
    let mut h_chars = haystack.char_indices().peekable();
    let mut prev_end: Option<usize> = None;
    for nc in needle.chars() {
        let mut found = None;
        for (i, hc) in h_chars.by_ref() {
            if hc == nc {
                found = Some((i, i + hc.len_utf8()));
                break;
            }
        }
        let (pos, end) = found?;
        if prev_end == Some(pos) {
            score += 8;
        } else if pos == 0 || haystack.as_bytes().get(pos.saturating_sub(1)) == Some(&b' ') {
            score += 6;
        } else {
            score += 1;
        }
        prev_end = Some(end);
    }
    Some(score)
}

pub fn show(
    ctx: &egui::Context,
    palette: &Palette,
    state: &mut PaletteState,
    commands: &[PaletteCommand],
) -> Option<PaletteAction> {
    let (escape, enter) = deco::modal_keys(ctx, "quack-palette");
    let (up, down, pointer_moved) = ctx.input(|i| {
        (
            i.key_pressed(Key::ArrowUp),
            i.key_pressed(Key::ArrowDown),
            i.pointer.delta() != egui::Vec2::ZERO,
        )
    });
    let kb_moved = up || down;
    if escape {
        return Some(PaletteAction::Close);
    }
    let matches = filter_commands(commands, &state.query);
    if !matches.is_empty() {
        if up {
            state.selected = if state.selected == 0 {
                matches.len() - 1
            } else {
                state.selected - 1
            };
        }
        if down {
            state.selected = (state.selected + 1) % matches.len();
        }
        state.selected = state.selected.min(matches.len() - 1);
    } else {
        state.selected = 0;
    }

    if enter {
        if let Some(cmd) = matches.get(state.selected) {
            return Some(PaletteAction::Run(cmd.id.clone()));
        }
    }

    let mut action = None;
    let width = 520.0_f32.min(ctx.content_rect().width() - 48.0);
    egui::Modal::new(Id::unique("quack-command-palette"))
        .backdrop_color(palette.scrim)
        .frame(deco::panel_frame(palette))
        .show(ctx, |ui| {
            ui.set_width(width);
            let before = state.query.clone();
            let input_id = Id::unique("quack-command-palette-input");
            let resp = ui.add(
                TextEdit::singleline(&mut state.query)
                    .id(input_id)
                    .hint_text(tr!("Type a command…", "Digite um comando…"))
                    .font(palette.text_font(14.0))
                    .desired_width(width)
                    .frame(egui::Frame::NONE),
            );
            resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, tr!("Command palette", "Paleta de comandos")));
            if state.fresh {
                resp.request_focus();
                state.fresh = false;
            }
            if state.query != before {
                state.selected = 0;
            }
            ui.add_space(6.0);
            let (sep, _) = ui.allocate_exact_size(vec2(width, 1.0), Sense::hover());
            deco::rule(ui.painter(), sep.left_center(), sep.right_center(), palette.separator, palette);
            ui.add_space(6.0);
            if matches.is_empty() {
                let (rect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
                deco::label_in(ui, rect, tr!("No commands found", "Nenhum comando encontrado"), palette.text_font(13.0), palette.text_tertiary);
            } else {
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for (idx, cmd) in matches.iter().enumerate() {
                        let (row, r) = ui.allocate_exact_size(vec2(width, 32.0), Sense::click());
                        r.widget_info(|| WidgetInfo::labeled(Role::Button, true, &cmd.label));
                        let active = idx == state.selected;
                        if active || r.hovered() {
                            let fill = if active { palette.selection } else { palette.hover };
                            ui.painter().rect_filled(row, CornerRadius::same(7), fill);
                        }
                        if active {
                            ui.painter().rect_stroke(
                                row,
                                CornerRadius::same(7),
                                Stroke::new(palette.hairline(), palette.separator_strong),
                                StrokeKind::Inside,
                            );
                        }
                        let fg = if active { palette.selection_text } else { palette.text };
                        let right = if cmd.shortcut.is_empty() {
                            row.right() - 10.0
                        } else {
                            deco::label_right(
                                ui,
                                Rect::from_min_max(row.min, pos2(row.right() - 10.0, row.bottom())),
                                &cmd.shortcut,
                                palette.text_font(11.0),
                                palette.text_tertiary,
                            )
                            .left()
                                - 12.0
                        };
                        deco::label_in(
                            ui,
                            Rect::from_min_max(pos2(row.left() + 10.0, row.top()), pos2(right, row.bottom())),
                            &cmd.label,
                            palette.text_font(13.0),
                            fg,
                        );
                        if active && kb_moved {
                            r.scroll_to_me(Some(egui::Align::Center));
                        }
                        if r.hovered() && pointer_moved {
                            state.selected = idx;
                        }
                        if r.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if r.clicked() {
                            action = Some(PaletteAction::Run(cmd.id.clone()));
                        }
                    }
                });
            }
        });
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_matches_subsequence_and_prefers_prefix() {
        let cmds = vec![
            PaletteCommand { id: "split".into(), label: "Split pane".into(), shortcut: "Ctrl+\\".into() },
            PaletteCommand { id: "hidden".into(), label: "Show hidden files".into(), shortcut: "Ctrl+H".into() },
            PaletteCommand { id: "dupes".into(), label: "Find duplicates".into(), shortcut: String::new() },
        ];
        let m = filter_commands(&cmds, "dup");
        assert_eq!(m.first().map(|c| c.id.as_str()), Some("dupes"));
        let m2 = filter_commands(&cmds, "spa");
        assert_eq!(m2.first().map(|c| c.id.as_str()), Some("split"));
        assert!(filter_commands(&cmds, "zzz").is_empty());
    }
}
