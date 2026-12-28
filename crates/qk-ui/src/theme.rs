//! Visual system: one monochrome look in dark and light, its measurements and type.
//!
//! Everything in the UI reads tokens from [`Palette`] instead of hard-coding a
//! colour or a size. Hue lives only in the tag dots (`tag_set`).

use std::sync::{Arc, LazyLock};

use egui::{
    Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Visuals,
};


/// Sizes and measurements the UI draws with.
#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub tab_strip_h: f32,
    pub toolbar_h: f32,
    pub status_h: f32,
    pub sidebar_w: f32,
    /// Sidebar width below [`Metrics::NARROW`] window width.
    pub sidebar_w_narrow: f32,
    pub sidebar_row_h: f32,
    pub pane_w: f32,
    pub pane_w_narrow: f32,
    pub column_w: f32,
    pub column_header_h: f32,
    pub column_item_h: f32,
    pub row_h: f32,
    pub list_header_h: f32,
    pub icon_cell: f32,
    /// Height of one row of icons: art, two lines of name, the metadata.
    pub icon_cell_h: f32,
    /// How large a view draws its items, 1.0 being standard (Ctrl+wheel).
    pub item: f32,
    pub icon_cell_radius: u8,
    pub icon_glyph: f32,
    pub item_radius: u8,
    pub window_radius: u8,
    pub panel_radius: u8,
    pub menu_w: f32,
    pub menu_radius: u8,
    pub menu_item_h: f32,
    /// Go to folder: the suggestion list's most width.
    pub path_list_w: f32,
    /// Go to folder: the field's height and inner padding, and the gap to
    /// the list under it.
    pub path_box_h: f32,
    pub path_box_pad: f32,
    pub path_list_gap: f32,
    /// The card that follows the pointer while dragging files: its size,
    /// the inset of the picture, the icon when there is none, the count
    /// badge's least radius; how faded dragged items stay, and the ring
    /// around the folder that takes them.
    pub drag_card: f32,
    pub drag_inset: f32,
    pub drag_icon: f32,
    pub drag_badge_r: f32,
    pub dragged_opacity: f32,
    pub drop_ring: f32,
    /// First run: the welcome's column width and one shortcut row.
    pub welcome_w: f32,
    pub welcome_row_h: f32,
    /// The welcome's mark, its title size, and the space after the mark and
    /// after the keys.
    pub welcome_mark: f32,
    pub welcome_title: f32,
    pub welcome_gap: f32,
    /// The search scope switch: a segment's side padding and its longest label.
    pub scope_pad: f32,
    pub scope_label_max: f32,
    pub dialog_w: f32,
    /// Width handles: how far an edge's handle reaches, and the handle at
    /// the foot of a column divider.
    pub grip_reach: f32,
    pub grip_foot: egui::Vec2,
    /// Quick Look of a song: the cover's side, the gap to the text, the
    /// widest the pair gets, the title's size, the wave's height and the
    /// gaps above and below it, and the note drawn when there is no cover.
    pub audio_cover: f32,
    pub audio_gap: f32,
    pub audio_w: f32,
    pub audio_wave_h: f32,
    pub audio_title: f32,
    pub audio_wave_gap: f32,
    pub audio_times_gap: f32,
    pub audio_icon: f32,
    pub dialog_radius: u8,
    /// Quick Look margins: top, sides, bottom.
    pub ql_margin: [f32; 3],
    /// Horizontal inset of a selected row inside its column.
    pub selection_inset: f32,
    /// Hairline weight for rules and separators: one physical pixel once
    /// the palette knows the screen ([`Palette::at_scale`]).
    pub rule: f32,
    /// Hover plate behind toolbar, pane and Quick Look icon buttons.
    pub icon_button_radius: u8,
    /// Preview pane: label/value rows, full-width buttons and the gap between them.
    pub pane_row_h: f32,
    /// A row of the Info tab, tighter than the preview's.
    pub info_row_h: f32,
    /// Info: space between sections, the label column, a small
    /// button, the access menu button, one line of the hash, and the tag
    /// dots (dot, ring around a set tag, distance between dots).
    pub info_gap: f32,
    pub info_label_w: f32,
    pub info_button_h: f32,
    pub access_h: f32,
    pub info_line_h: f32,
    pub tag_dot_r: f32,
    pub tag_ring_r: f32,
    pub tag_dot_step: f32,
    pub pane_button_h: f32,
    pub pane_button_gap: f32,
    /// Height of the single item's picture, and of the fanned pictures of a
    /// multiple selection (card size and the step between cards).
    pub pane_art_h: f32,
    pub pane_stack_h: f32,
    pub pane_card: [f32; 2],
    pub pane_card_step: [f32; 2],
    /// Preview pane Chrome & layout tokens (`[top, bottom]` padding, tabs band,
    /// pin button side, min art/facts heights, icon square side, histogram height,
    /// info name field height).
    pub pane_pad_v: [f32; 2],
    pub pane_tabs_h: f32,
    pub pane_pin: f32,
    pub pane_art_min: f32,
    pub pane_facts_min: f32,
    pub pane_icon: f32,
    pub pane_hist_h: f32,
    pub pane_name_h: f32,
    /// Gallery: the strip of small pictures under the stage, its cells and
    /// the distance between cell starts; the round arrows on the stage.
    pub gallery_strip_h: f32,
    pub gallery_cell: [f32; 2],
    pub gallery_step: f32,
    pub gallery_arrow: f32,
    /// Side margin of the content's own pages (search results, trash) and
    /// the height of the bar of buttons at their top.
    pub page_pad: f32,
    pub page_bar_h: f32,
    /// Trash list: the width of its "Deleted" and "Size" columns.
    pub trash_deleted_w: f32,
    pub trash_size_w: f32,
    /// Operations panel: its width and the height of one operation; the
    /// undo toast's height.
    pub op_panel_w: f32,
    pub op_row_h: f32,
    pub toast_h: f32,
    /// Settings: the page's top and side margin, its widest column, a
    /// row with a control, a row of a list, the segmented switch, the on/off
    /// switch, the slider's track, a theme tile, the columns sketch and a
    /// row of the list preview.
    pub settings_pad: [f32; 2],
    pub settings_w: f32,
    pub settings_row_h: f32,
    pub settings_list_row_h: f32,
    pub settings_seg_h: f32,
    pub settings_switch: [f32; 2],
    pub settings_slider_w: f32,
    pub settings_tile: [f32; 2],
    pub settings_sketch_h: f32,
    pub settings_preview_row_h: f32,
}

impl Metrics {
    /// Window width below which the sidebar and the pane shrink.
    pub const NARROW: f32 = 1360.0;

    /// The measurements with rows `rows` times their standard height.
    fn new(rows: f32) -> Self {
        let mut m = Self::standard();
        for h in [
            &mut m.sidebar_row_h,
            &mut m.column_header_h,
            &mut m.column_item_h,
            &mut m.row_h,
            &mut m.list_header_h,
            &mut m.menu_item_h,
            &mut m.pane_row_h,
            &mut m.info_row_h,
            &mut m.pane_name_h,
            &mut m.welcome_row_h,
            &mut m.settings_row_h,
            &mut m.settings_list_row_h,
            &mut m.settings_preview_row_h,
        ] {
            *h = (*h * rows).round();
        }
        m
    }

    fn standard() -> Self {
        Self {
            tab_strip_h: 36.0,
            toolbar_h: 46.0,
            status_h: 28.0,
            sidebar_w: 224.0,
            sidebar_w_narrow: 208.0,
            sidebar_row_h: 24.0,
            pane_w: 336.0,
            pane_w_narrow: 300.0,
            column_w: 220.0,
            column_header_h: 28.0,
            column_item_h: 26.0,
            row_h: 29.0,
            list_header_h: 28.0,
            icon_cell: 146.0,
            icon_cell_h: 178.0,
            item: 1.0,
            icon_cell_radius: 12,
            icon_glyph: 16.0,
            item_radius: 5,
            window_radius: 10,
            panel_radius: 10,
            menu_w: 236.0,
            menu_radius: 10,
            menu_item_h: 25.0,
            path_list_w: 752.0,
            path_box_h: 30.0,
            path_box_pad: 10.0,
            path_list_gap: 6.0,
            drag_card: 88.0,
            drag_inset: 10.0,
            drag_icon: 30.0,
            drag_badge_r: 10.0,
            dragged_opacity: 0.55,
            drop_ring: 1.5,
            welcome_w: 460.0,
            welcome_row_h: 36.0,
            welcome_mark: 40.0,
            welcome_title: 24.0,
            welcome_gap: 24.0,
            scope_pad: 12.0,
            scope_label_max: 220.0,
            grip_reach: 3.0,
            grip_foot: egui::vec2(10.0, 20.0),
            dialog_w: 580.0,
            dialog_radius: 14,
            ql_margin: [46.0, 150.0, 54.0],
            audio_cover: 240.0,
            audio_gap: 40.0,
            audio_w: 900.0,
            audio_wave_h: 74.0,
            audio_title: 24.0,
            audio_wave_gap: 28.0,
            audio_times_gap: 16.0,
            audio_icon: 64.0,
            selection_inset: 6.0,
            rule: 1.0,
            icon_button_radius: 8,
            info_row_h: 27.0,
            info_gap: 14.0,
            info_label_w: 80.0,
            info_button_h: 30.0,
            access_h: 26.0,
            info_line_h: 18.0,
            tag_dot_r: 4.5,
            tag_ring_r: 7.5,
            tag_dot_step: 16.0,
            pane_row_h: 30.0,
            pane_button_h: 36.0,
            pane_button_gap: 8.0,
            pane_art_h: 270.0,
            pane_stack_h: 260.0,
            pane_card: [140.0, 190.0],
            pane_card_step: [26.0, 20.0],
            pane_pad_v: [10.0, 20.0],
            pane_tabs_h: 42.0,
            pane_pin: 28.0,
            pane_art_min: 120.0,
            pane_facts_min: 140.0,
            pane_icon: 140.0,
            pane_hist_h: 46.0,
            pane_name_h: 36.0,
            gallery_strip_h: 131.0,
            gallery_cell: [114.0, 89.0],
            gallery_step: 122.0,
            gallery_arrow: 36.0,
            page_pad: 22.0,
            page_bar_h: 32.0,
            trash_deleted_w: 106.0,
            trash_size_w: 100.0,
            op_panel_w: 380.0,
            op_row_h: 90.0,
            toast_h: 44.0,
            settings_pad: [30.0, 48.0],
            settings_w: 640.0,
            settings_row_h: 38.0,
            settings_list_row_h: 33.0,
            settings_seg_h: 30.0,
            settings_switch: [34.0, 20.0],
            settings_slider_w: 180.0,
            settings_tile: [148.0, 92.0],
            settings_sketch_h: 116.0,
            settings_preview_row_h: 28.0,
        }
    }

    pub fn sidebar_width(&self, window_w: f32) -> f32 {
        if window_w < Self::NARROW { self.sidebar_w_narrow } else { self.sidebar_w }
    }

    pub fn pane_width(&self, window_w: f32) -> f32 {
        if window_w < Self::NARROW { self.pane_w_narrow } else { self.pane_w }
    }
}

/// The type ramp: sizes by tier (metadata up to 12 pt, body, titles from
/// 15 pt), and whether titles set in medium go semibold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ramp {
    pub small: f32,
    pub body: f32,
    pub title: f32,
    pub strong_titles: bool,
}

impl Ramp {
    /// A shade under the sizes the widgets ask for: the dense look, chosen
    /// over an airy and an editorial one (see git history).
    pub const STANDARD: Ramp = Ramp { small: 0.96, body: 0.96, title: 0.94, strong_titles: false };

    fn size(&self, size: f32) -> f32 {
        let tier = if size <= 12.0 {
            self.small
        } else if size >= 15.0 {
            self.title
        } else {
            self.body
        };
        size * tier
    }
}

/// What the person chose about the look, in Appearance and Accessibility.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub dark: bool,
    /// Type size, 1.0 being standard.
    pub text: f32,
    /// Row height, 1.0 being standard.
    pub density: f32,
    pub high_contrast: bool,
    pub reduce_motion: bool,
    pub focus_ring: bool,
}

impl Look {
    pub fn plain(dark: bool) -> Self {
        Self { dark, text: 1.0, density: 1.0, high_contrast: false, reduce_motion: false, focus_ring: false }
    }

    pub fn from_config(config: &qk_core::Config) -> Self {
        Self {
            dark: config.dark,
            text: f32::from(config.text_scale) / 100.0,
            density: config.density.factor(),
            high_contrast: config.high_contrast,
            reduce_motion: config.reduce_motion,
            focus_ring: config.focus_ring,
        }
    }
}

/// Colour roles plus the measurements.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub m: Metrics,
    /// Every font size is multiplied by this.
    pub text_scale: f32,
    /// Outline the item the keyboard is on.
    pub focus_ring: bool,
    /// Physical pixels per point this frame; see [`Palette::at_scale`].
    pub ppp: f32,
    /// How each tier of type is sized and weighted.
    pub ramp: Ramp,

    /// Tab strip and status bar.
    pub chrome: Color32,
    pub sidebar: Color32,
    /// Preview / information pane on the right.
    pub pane: Color32,
    pub content: Color32,
    pub toolbar: Color32,
    pub selection: Color32,
    pub selection_text: Color32,
    pub hover: Color32,
    /// Active button, drop target, progress track.
    pub raised: Color32,
    pub separator: Color32,
    /// Border of menus, dialogs, outline buttons and keycaps.
    pub separator_strong: Color32,
    pub text: Color32,
    pub text_secondary: Color32,
    /// Labels, metadata and icons at rest.
    pub text_tertiary: Color32,
    pub text_disabled: Color32,
    pub primary_fill: Color32,
    pub primary_text: Color32,
    /// Failure tone: unreadable folder, refused operation.
    pub danger: Color32,
    pub window_border: Color32,
    /// Floating surfaces: menus, progress.
    pub floating: Color32,
    /// Modal dialog background (`#1a1a1a` dark / `#fbfbf9` light).
    pub dialog: Color32,
    /// Line-number gutter in code views (`#4a4a48` dark / `#9a9a95` light).
    pub line_number: Color32,
    /// Quick Look panel: darker than the window.
    pub viewer: Color32,
    /// Dim layer drawn behind overlays.
    pub scrim: Color32,
    /// Pages drawn as thumbnails: they look the same in both themes.
    pub paper: Paper,
}

#[derive(Clone, Copy, Debug)]
pub struct Paper {
    pub sheet: Color32,
    pub ink: Color32,
    /// Every other row of a spreadsheet.
    pub zebra: Color32,
    /// Code and markdown cards.
    pub code: Color32,
    pub code_text: Color32,
    pub code_head: Color32,
    pub code_gutter: Color32,
    /// Play mark and running-time label over a video frame.
    pub badge: Color32,
    pub badge_label: Color32,
    /// The box drawn for archives.
    pub crate_body: Color32,
    pub crate_lid: Color32,
    /// Under a thumbnail, so a white page reads on a light window.
    pub shadow: Color32,
}

impl Paper {
    fn new(dark: bool) -> Self {
        Self {
            sheet: rgb(0xef, 0xee, 0xea),
            ink: rgb(0x26, 0x26, 0x26),
            zebra: rgb(0xe4, 0xe3, 0xde),
            code: rgb(0x14, 0x14, 0x14),
            code_text: rgb(0xef, 0xee, 0xea),
            code_head: rgb(0xc9, 0xc8, 0xc3),
            code_gutter: rgb(0x5a, 0x5a, 0x58),
            badge: Color32::from_rgba_unmultiplied(0x13, 0x13, 0x13, 140),
            badge_label: Color32::from_rgba_unmultiplied(0x13, 0x13, 0x13, 210),
            crate_body: rgb(0x36, 0x36, 0x35),
            crate_lid: rgb(0x45, 0x45, 0x43),
            shadow: if dark { Color32::from_black_alpha(128) } else { Color32::from_black_alpha(40) },
        }
    }
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        Self::with(Look::plain(dark))
    }

    /// The palette for a look: rows follow density and, past 100 %, the text.
    pub fn with(look: Look) -> Self {
        let mut palette = Self::base(look.dark);
        palette.m = Metrics::new(look.density * look.text.max(1.0));
        // The sidebar holds names and free space side by side: it widens with the text.
        let wider = look.text.max(1.0);
        palette.m.sidebar_w = (palette.m.sidebar_w * wider).round();
        palette.m.sidebar_w_narrow = (palette.m.sidebar_w_narrow * wider).round();
        palette.m.menu_w = (palette.m.menu_w * wider).round();
        palette.text_scale = look.text;
        palette.focus_ring = look.focus_ring;
        if look.high_contrast {
            palette.contrast();
        }
        palette
    }

    /// The palette for a screen of `ppp` physical pixels per point: rules
    /// become one pixel wide at any scale, never a blurred 1.25 or 1.5.
    pub fn at_scale(mut self, ppp: f32) -> Self {
        self.ppp = ppp.max(0.1);
        self.m.rule = self.hairline();
        self
    }

    /// One physical pixel, in points.
    pub fn hairline(&self) -> f32 {
        1.0 / self.ppp
    }

    /// The palette a view draws its items with, `s` times their standard
    /// size. Text keeps the size chosen in Appearance, and menus opened from
    /// the items keep their rows.
    pub fn items(&self, s: f32) -> Self {
        let mut palette = *self;
        let m = &mut palette.m;
        m.item = s;
        for h in [&mut m.column_item_h, &mut m.row_h, &mut m.icon_cell, &mut m.gallery_strip_h, &mut m.gallery_step] {
            *h = (*h * s).round();
        }
        m.gallery_cell = m.gallery_cell.map(|w| (w * s).round());
        // The art grows; the two lines of name and the metadata under it do not.
        let art = Self::ICON_ART_H;
        m.icon_cell_h = (art * s + m.icon_cell_h - art).round();
        palette
    }

    /// The part of an icon cell taken by the art, at standard size.
    pub const ICON_ART_H: f32 = 128.0;

    /// Secondary text and rules pushed toward the text: still grey, easier to tell apart.
    fn contrast(&mut self) {
        if self.dark {
            self.text = rgb(0xf6, 0xf5, 0xf2);
            self.text_secondary = rgb(0xd6, 0xd5, 0xd1);
            self.text_tertiary = rgb(0xad, 0xac, 0xa8);
            self.text_disabled = rgb(0x7a, 0x7a, 0x77);
            self.separator = rgb(0x3c, 0x3c, 0x3b);
            self.separator_strong = rgb(0x5c, 0x5c, 0x5a);
            self.selection = rgb(0x2e, 0x2e, 0x2d);
        } else {
            self.text = rgb(0x05, 0x05, 0x05);
            self.text_secondary = rgb(0x26, 0x26, 0x24);
            self.text_tertiary = rgb(0x4e, 0x4e, 0x4b);
            self.text_disabled = rgb(0x86, 0x86, 0x81);
            self.separator = rgb(0xb4, 0xb4, 0xae);
            self.separator_strong = rgb(0x8e, 0x8e, 0x89);
            self.selection = rgb(0xdc, 0xdc, 0xd6);
        }
        self.selection_text = self.text;
        self.hover = alpha(self.text, 16);
    }

    fn base(dark: bool) -> Self {
        let m = Metrics::new(1.0);
        if dark {
            let text = rgb(0xec, 0xeb, 0xe7);
            Self {
                dark,
                m,
                text_scale: 1.0,
                focus_ring: false,
                ppp: 1.0,
                ramp: Ramp::STANDARD,
                chrome: rgb(0x0f, 0x0f, 0x0f),
                sidebar: rgb(0x14, 0x14, 0x14),
                pane: rgb(0x14, 0x14, 0x14),
                content: rgb(0x18, 0x18, 0x18),
                toolbar: rgb(0x18, 0x18, 0x18),
                selection: rgb(0x1f, 0x1f, 0x1f),
                selection_text: text,
                hover: alpha(text, 8),
                raised: rgb(0x29, 0x29, 0x29),
                separator: rgb(0x24, 0x24, 0x24),
                separator_strong: rgb(0x35, 0x35, 0x35),
                text,
                text_secondary: rgb(0xa9, 0xa8, 0xa4),
                text_tertiary: rgb(0x75, 0x75, 0x72),
                text_disabled: rgb(0x4e, 0x4e, 0x4c),
                primary_fill: rgb(0xf4, 0xf3, 0xef),
                primary_text: rgb(0x12, 0x12, 0x12),
                danger: rgb(0xff, 0x6b, 0x5e),
                window_border: rgb(0x08, 0x08, 0x08),
                floating: rgb(0x1c, 0x1c, 0x1c),
                dialog: rgb(0x1a, 0x1a, 0x1a),
                line_number: rgb(0x4a, 0x4a, 0x48),
                viewer: rgb(0x0d, 0x0d, 0x0d),
                scrim: Color32::from_black_alpha(133),
                paper: Paper::new(true),
            }
        } else {
            let text = rgb(0x16, 0x16, 0x16);
            Self {
                dark,
                m,
                text_scale: 1.0,
                focus_ring: false,
                ppp: 1.0,
                ramp: Ramp::STANDARD,
                chrome: rgb(0xed, 0xed, 0xea),
                sidebar: rgb(0xf2, 0xf2, 0xef),
                pane: rgb(0xf2, 0xf2, 0xef),
                content: rgb(0xf8, 0xf8, 0xf6),
                toolbar: rgb(0xf8, 0xf8, 0xf6),
                selection: rgb(0xe9, 0xe9, 0xe5),
                selection_text: text,
                hover: alpha(text, 8),
                raised: rgb(0xdf, 0xdf, 0xda),
                separator: rgb(0xe0, 0xe0, 0xdb),
                separator_strong: rgb(0xcf, 0xcf, 0xc9),
                text,
                text_secondary: rgb(0x4b, 0x4b, 0x48),
                text_tertiary: rgb(0x80, 0x80, 0x7b),
                text_disabled: rgb(0xb4, 0xb4, 0xae),
                primary_fill: rgb(0x16, 0x16, 0x16),
                primary_text: rgb(0xf6, 0xf6, 0xf3),
                danger: rgb(0xc0, 0x2f, 0x22),
                window_border: rgb(0xcf, 0xcf, 0xc9),
                floating: rgb(0xfb, 0xfb, 0xf9),
                dialog: rgb(0xfb, 0xfb, 0xf9),
                line_number: rgb(0x9a, 0x9a, 0x95),
                viewer: rgb(0xfb, 0xfb, 0xf9),
                scrim: Color32::from_rgba_unmultiplied(0x14, 0x14, 0x14, 72),
                paper: Paper::new(false),
            }
        }
    }

    // --- type ------------------------------------------------------------

    /// Geist 400: body text.
    pub fn text_font(&self, size: f32) -> FontId {
        FontId::new(self.ramp.size(size) * self.text_scale, GEIST_FAMILY.clone())
    }

    /// Geist 500: labels, current item, buttons.
    pub fn medium_font(&self, size: f32) -> FontId {
        let family = if self.ramp.strong_titles && size >= 15.0 { &*GEIST_SEMIBOLD_FAMILY } else { &*GEIST_MEDIUM_FAMILY };
        FontId::new(self.ramp.size(size) * self.text_scale, family.clone())
    }

    /// Geist 600.
    pub fn strong_font(&self, size: f32) -> FontId {
        FontId::new(self.ramp.size(size) * self.text_scale, GEIST_SEMIBOLD_FAMILY.clone())
    }

    /// Geist Mono: only code content and the BLAKE3 hash.
    pub fn mono_font(&self, size: f32) -> FontId {
        FontId::new(size * self.text_scale, FontFamily::Monospace)
    }

    /// Mono at 500, for headings inside code and text previews.
    pub fn mono_medium_font(&self, size: f32) -> FontId {
        FontId::new(size * self.text_scale, GEIST_MONO_MEDIUM_FAMILY.clone())
    }

    /// Section labels and column heads: Geist 500 at 11.5, no caps, no tracking.
    pub fn label_font(&self) -> FontId {
        self.medium_font(11.5)
    }
}

fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn alpha(color: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

const GEIST: &str = "geist";
const GEIST_MEDIUM: &str = "geist-medium";
const GEIST_SEMIBOLD: &str = "geist-semibold";
const GEIST_MONO: &str = "geist-mono";
const GEIST_MONO_MEDIUM: &str = "geist-mono-medium";

/// Font families installed once at startup. Named families fall back to Geist
/// and then to egui's stack, so glyphs a face lacks (arrows, ellipsis) still draw.
const NAMED_FAMILIES: [(&str, &[u8], &[&str]); 5] = [
    (GEIST, include_bytes!("../../../assets/fonts/Geist-Regular.ttf"), &[]),
    (GEIST_MEDIUM, include_bytes!("../../../assets/fonts/Geist-Medium.ttf"), &[GEIST]),
    (GEIST_SEMIBOLD, include_bytes!("../../../assets/fonts/Geist-SemiBold.ttf"), &[GEIST]),
    (GEIST_MONO, include_bytes!("../../../assets/fonts/GeistMono-Regular.ttf"), &[GEIST]),
    (GEIST_MONO_MEDIUM, include_bytes!("../../../assets/fonts/GeistMono-Medium.ttf"), &[GEIST_MONO, GEIST]),
];

/// Fonts and the look. Embedded faces are installed once at startup.
pub fn install(ctx: &Context, look: Look) {
    install_fonts(ctx);
    apply(ctx, look);
}

/// The look alone, for a change made while the app runs.
pub fn apply(ctx: &Context, look: Look) {
    let ppp = ctx.pixels_per_point();
    for (theme, dark) in [(egui::Theme::Dark, true), (egui::Theme::Light, false)] {
        let palette = Palette::with(Look { dark, ..look }).at_scale(ppp);
        let mut style = (*ctx.style_of(theme)).clone();
        style.text_styles = text_styles(&palette);
        style.spacing.item_spacing = egui::vec2(6.0, 4.0);
        style.spacing.button_padding = egui::vec2(10.0, 4.0);
        style.spacing.menu_margin = egui::Margin::same(5);
        style.visuals = visuals(&palette);
        // Reduce motion: switches flip and scrolls jump.
        let still = egui::Style::default();
        style.animation_time = if look.reduce_motion { 0.0 } else { still.animation_time };
        style.scroll_animation =
            if look.reduce_motion { egui::style::ScrollAnimation::none() } else { still.scroll_animation };
        ctx.set_style_of(theme, style);
    }

    ctx.set_theme(if look.dark { egui::ThemePreference::Dark } else { egui::ThemePreference::Light });
}

fn text_styles(palette: &Palette) -> std::collections::BTreeMap<TextStyle, FontId> {
    [
        (TextStyle::Small, palette.text_font(11.5)),
        (TextStyle::Body, palette.text_font(13.0)),
        (TextStyle::Button, palette.medium_font(13.0)),
        (TextStyle::Heading, palette.medium_font(17.0)),
        (TextStyle::Monospace, palette.mono_font(12.5)),
    ]
    .into()
}

fn visuals(palette: &Palette) -> Visuals {
    let mut v = if palette.dark { Visuals::dark() } else { Visuals::light() };
    v.panel_fill = palette.content;
    v.window_fill = palette.floating;
    v.extreme_bg_color = palette.chrome;
    v.faint_bg_color = palette.hover;
    v.override_text_color = Some(palette.text);
    v.window_stroke = Stroke::new(palette.m.rule, palette.separator_strong);
    v.window_corner_radius = CornerRadius::same(palette.m.dialog_radius);
    v.menu_corner_radius = CornerRadius::same(palette.m.menu_radius);
    v.widgets.noninteractive.bg_stroke = Stroke::new(palette.m.rule, palette.separator);
    v.widgets.noninteractive.fg_stroke = Stroke::new(palette.m.rule, palette.text);
    v.widgets.inactive.bg_fill = palette.chrome;
    v.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    v.widgets.inactive.bg_stroke = Stroke::new(palette.m.rule, palette.separator_strong);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, palette.text);
    v.widgets.hovered.bg_fill = palette.raised;
    v.widgets.hovered.weak_bg_fill = palette.raised;
    v.widgets.hovered.bg_stroke = Stroke::new(palette.m.rule, palette.text_tertiary);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, palette.text);
    v.widgets.active.bg_fill = palette.raised;
    v.widgets.active.weak_bg_fill = palette.raised;
    v.widgets.active.fg_stroke = Stroke::new(1.0, palette.text);
    v.selection.bg_fill = alpha(palette.text, 56);
    v.selection.stroke = Stroke::new(1.0, palette.text);
    v.text_cursor.stroke = Stroke::new(1.5, palette.text);
    let shadow = egui::epaint::Shadow {
        offset: [0, 18],
        blur: 44,
        spread: 0,
        color: Color32::from_black_alpha(if palette.dark { 140 } else { 40 }),
    };
    v.window_shadow = shadow;
    v.popup_shadow = shadow;
    v
}

fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();

    let fallback: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();

    for (name, bytes, chain) in NAMED_FAMILIES {
        fonts.font_data.insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
        let mut list = vec![name.to_owned()];
        list.extend(chain.iter().map(|s| (*s).to_owned()));
        list.extend(fallback.iter().cloned());
        fonts.families.insert(FontFamily::Name(name.into()), list);
    }

    // Geist leads the default stacks so unstyled text matches the app.
    if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
        family.insert(0, GEIST.to_owned());
    }
    if let Some(family) = fonts.families.get_mut(&FontFamily::Monospace) {
        family.insert(0, GEIST_MONO.to_owned());
    }

    ctx.set_fonts(fonts);
}

static GEIST_FAMILY: LazyLock<FontFamily> = LazyLock::new(|| FontFamily::Name(GEIST.into()));
static GEIST_MEDIUM_FAMILY: LazyLock<FontFamily> = LazyLock::new(|| FontFamily::Name(GEIST_MEDIUM.into()));
static GEIST_SEMIBOLD_FAMILY: LazyLock<FontFamily> = LazyLock::new(|| FontFamily::Name(GEIST_SEMIBOLD.into()));
static GEIST_MONO_MEDIUM_FAMILY: LazyLock<FontFamily> = LazyLock::new(|| FontFamily::Name(GEIST_MONO_MEDIUM.into()));


#[cfg(test)]
mod tests {
    use super::*;

    /// Every embedded face must parse and outline a glyph: a broken font would
    /// silently fall back to egui's default.
    #[test]
    fn every_face_parses_and_outlines() {
        for (name, bytes, _) in NAMED_FAMILIES {
            let font =
                ab_glyph::FontRef::try_from_slice(bytes).unwrap_or_else(|_| panic!("{name} did not parse"));
            let glyph = ab_glyph::Font::glyph_id(&font, 'a');
            assert!(ab_glyph::Font::outline(&font, glyph).is_some(), "{name} has no outline for 'a'");
        }
    }

    /// Every Geist face patched with `scripts/patch-geist-tnum.py` draws
    /// digits `'0'..'9'` at identical horizontal advance.
    #[test]
    fn geist_digits_are_tabular() {
        use ab_glyph::{Font, ScaleFont};
        let mut checked = 0usize;
        for (name, bytes, _) in NAMED_FAMILIES {
            if !name.starts_with("geist") {
                continue;
            }
            checked += 1;
            let font = ab_glyph::FontRef::try_from_slice(bytes).unwrap();
            let scaled = font.as_scaled(13.0);
            let advances: Vec<f32> = ('0'..='9').map(|ch| scaled.h_advance(font.glyph_id(ch))).collect();
            let min = advances.iter().copied().fold(f32::INFINITY, f32::min);
            let max = advances.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            assert!(
                max - min < 0.01,
                "{name} digits are not tabular: min={min} max={max} advances={advances:?}"
            );
        }
        assert!(checked > 0, "expected at least one Geist face");
    }

    /// Monochrome rule: every role except the tags and the danger tone is grey.
    #[test]
    fn only_tags_carry_hue() {
        for (dark, high_contrast) in [(true, false), (false, false), (true, true), (false, true)] {
            let p = Palette::with(Look { high_contrast, ..Look::plain(dark) });
            let greys = [
                p.chrome,
                p.sidebar,
                p.pane,
                p.content,
                p.toolbar,
                p.selection,
                p.raised,
                p.separator,
                p.separator_strong,
                p.text,
                p.text_secondary,
                p.text_tertiary,
                p.primary_fill,
                p.primary_text,
                p.dialog,
                p.line_number,
            ];
            for color in greys {
                let spread =
                    color.r().max(color.g()).max(color.b()) - color.r().min(color.g()).min(color.b());
                assert!(spread <= 6, "{color:?} is not grey");
            }
        }
    }
}
