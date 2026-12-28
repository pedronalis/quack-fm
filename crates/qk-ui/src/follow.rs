//! A list of rows follows the item the keyboard moved to: when it changes
//! and is out of view, the list glides until it shows, or jumps under
//! Reduce motion.

use egui::{Id, Ui};

/// How long the glide takes.
const SECS: f32 = 0.16;

/// One row list: where its rows start, how tall they are, how tall the
/// view is.
pub struct Rows {
    pub top: f32,
    pub row_h: f32,
    pub view_h: f32,
}

#[derive(Clone, Copy)]
struct Glide {
    from: f32,
    to: f32,
    start: f64,
}

/// The offset to give the scroll area this frame, if any. `follow` is the
/// row to keep in view; `id` names the list (one per folder).
pub fn offset(ui: &Ui, id: Id, follow: Option<usize>, rows: Rows) -> Option<f32> {
    let seen_id = id.with("seen");
    let glide_id = id.with("glide");
    let now = ui.input(|i| i.time);
    let current: f32 = ui.data(|d| d.get_temp(id.with("offset"))).unwrap_or(0.0);
    let seen: Option<Option<usize>> = ui.data(|d| d.get_temp(seen_id));
    ui.data_mut(|d| d.insert_temp(seen_id, follow));
    // A revealed item may already be selected on the first frame. Jump there
    // before painting; later keyboard moves can glide from the stored offset.
    if let Some(row) = follow {
        if seen != Some(Some(row)) {
            if let Some(goal) = goal(current, row, &rows) {
                if seen.is_none() || ui.style().animation_time == 0.0 {
                    return Some(goal);
                }
                ui.data_mut(|d| d.insert_temp(glide_id, Glide { from: current, to: goal, start: now }));
            }
        }
    }
    let glide: Glide = ui.data(|d| d.get_temp(glide_id))?;
    let t = ((now - glide.start) as f32 / SECS).clamp(0.0, 1.0);
    if t >= 1.0 {
        ui.data_mut(|d| d.remove::<Glide>(glide_id));
    } else {
        ui.ctx().request_repaint();
    }
    Some(glide.from + (glide.to - glide.from) * egui::emath::easing::cubic_out(t))
}

/// Remembers the offset the list ended this frame at.
pub fn store(ui: &Ui, id: Id, offset: f32) {
    ui.data_mut(|d| d.insert_temp(id.with("offset"), offset));
}

/// Where the list should be for `row` to show with one row of room, or
/// `None` when it shows already.
fn goal(current: f32, row: usize, rows: &Rows) -> Option<f32> {
    let top = rows.top + row as f32 * rows.row_h;
    let bottom = top + rows.row_h;
    let room = rows.row_h.min(rows.view_h * 0.25);
    if top - room < current {
        Some((top - room).max(0.0))
    } else if bottom + room > current + rows.view_h {
        Some(bottom + room - rows.view_h)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_initial_selection_outside_the_view_scrolls_before_it_is_painted() {
        let ctx = egui::Context::default();
        let mut actual = None;
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.style_mut().animation_time = 0.0;
            actual = offset(ui, Id::unique("initial"), Some(12), Rows { top: 0.0, row_h: 20.0, view_h: 200.0 });
        });
        output.drop_without_applying_deltas();
        assert_eq!(actual, Some(80.0));
    }

    #[test]
    fn scrolls_only_when_the_row_is_out_of_view() {
        let rows = Rows { top: 0.0, row_h: 20.0, view_h: 200.0 };
        assert_eq!(goal(0.0, 3, &rows), None);
        // Row 12 ends at 260: the view moves so it ends 20 above the bottom.
        assert_eq!(goal(0.0, 12, &rows), Some(80.0));
        assert_eq!(goal(300.0, 10, &rows), Some(180.0));
        assert_eq!(goal(10.0, 0, &rows), Some(0.0));
    }
}
