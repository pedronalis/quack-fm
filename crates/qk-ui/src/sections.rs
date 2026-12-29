//! Where the items of a list or a grid stand: rows one after the other, each
//! group's starting over under its heading.

use egui::{pos2, vec2, Rect, Ui};

use crate::{deco, theme::Palette};

struct Section {
    heading: Option<(String, usize)>,
    first: usize,
    len: usize,
    /// Where its rows start, in content coordinates.
    top: f32,
}

pub struct Sections {
    all: Vec<Section>,
    per_row: usize,
    row_h: f32,
    head_h: f32,
    pub height: f32,
}

impl Sections {
    /// `count` items in rows from content y = `top`, or one section per heading.
    pub fn new(headings: Vec<(String, usize)>, count: usize, per_row: usize, row_h: f32, top: f32, head_h: f32) -> Self {
        let mut all = Vec::with_capacity(headings.len().max(1));
        let (mut first, mut y) = (0, top);
        let mut add = |heading: Option<(String, usize)>, len: usize| {
            if heading.is_some() {
                y += head_h;
            }
            all.push(Section { heading, first, len, top: y });
            first += len;
            y += len.div_ceil(per_row) as f32 * row_h;
        };
        if headings.is_empty() {
            add(None, count);
        }
        for heading in headings {
            let len = heading.1;
            add(Some(heading), len);
        }
        Self { all, per_row, row_h, head_h, height: y }
    }

    /// Where the row of an item starts.
    pub fn top_of(&self, index: usize) -> f32 {
        let at = self.all.partition_point(|s| s.first <= index).max(1) - 1;
        let section = &self.all[at];
        section.top + ((index - section.first) / self.per_row) as f32 * self.row_h
    }

    /// The rows that touch `low..=high`: where each starts and its items.
    pub fn rows(&self, low: f32, high: f32) -> impl Iterator<Item = (f32, std::ops::Range<usize>)> + '_ {
        let start = self.all.partition_point(|s| s.top < low).max(1) - 1;
        self.all[start..].iter().take_while(move |s| s.top <= high).flat_map(move |s| {
            let rows = s.len.div_ceil(self.per_row);
            let first = (((low - s.top) / self.row_h).floor().max(0.0) as usize).min(rows);
            let last = (((high - s.top) / self.row_h).floor().max(0.0) as usize + 1).min(rows);
            (first..last).map(move |row| {
                let from = s.first + row * self.per_row;
                (s.top + row as f32 * self.row_h, from..(from + self.per_row).min(s.first + s.len))
            })
        })
    }

    /// The headings on screen, `area` wide, over content that starts at its top.
    pub fn paint_headings(&self, ui: &Ui, palette: &Palette, area: Rect, low: f32, high: f32) {
        for section in &self.all {
            let Some((label, count)) = &section.heading else { continue };
            let top = section.top - self.head_h;
            if section.top < low || top > high {
                continue;
            }
            let line = Rect::from_min_size(pos2(area.left() + 12.0, area.top() + top), vec2(area.width() - 12.0, self.head_h + 4.0));
            let label = deco::label_in(ui, line, label, palette.medium_font(12.0), palette.text_secondary);
            let count = deco::label_in(ui, line.with_min_x(label.right() + 7.0), &count.to_string(), palette.text_font(11.0), palette.text_tertiary);
            let y = line.center().y;
            deco::rule(ui.painter(), pos2(count.right() + 11.0, y), pos2(line.right(), y), palette.separator, palette);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grid_starts_over_under_each_heading() {
        let groups = vec![("Folders".into(), 4), ("Images".into(), 1), ("Other".into(), 3)];
        let grid = Sections::new(groups, 8, 3, 100.0, 10.0, 30.0);
        let rows: Vec<_> = grid.rows(0.0, 1000.0).collect();
        assert_eq!(rows, [(40.0, 0..3), (140.0, 3..4), (270.0, 4..5), (400.0, 5..8)]);
        assert_eq!(grid.height, 500.0);
        for (top, items) in rows {
            assert!(items.clone().all(|index| grid.top_of(index) == top), "{items:?}");
        }
    }

    #[test]
    fn only_the_rows_in_view_are_drawn() {
        let groups = vec![("Folders".into(), 50), ("Images".into(), 50)];
        for headings in [vec![], groups] {
            let list = Sections::new(headings, 100, 1, 20.0, 0.0, 30.0);
            for low in [0.0, 5.0, 995.0, 1035.0, 1900.0, 5000.0] {
                let high = low + 90.0;
                let expected: Vec<_> = (0..100).filter(|&i| list.top_of(i) + 20.0 > low && list.top_of(i) <= high).collect();
                assert_eq!(list.rows(low, high).flat_map(|(_, items)| items).collect::<Vec<_>>(), expected, "from {low}");
            }
        }
        assert_eq!(Sections::new(vec![], 0, 1, 20.0, 0.0, 30.0).rows(0.0, 90.0).count(), 0);
    }
}
