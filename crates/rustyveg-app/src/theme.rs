//! The look of the interface, in one place: colors, text sizes, fonts, and the pieces every
//! panel is made of (title of what is edited, folding sections, search field, choices side by
//! side, icon buttons…). A panel picks from here rather than making up its own shades and sizes.

use std::sync::Arc;

use eframe::egui::{self, Align2, Color32, CornerRadius, FontFamily, FontId, Margin, Rect, Response, RichText, Sense, Stroke, StrokeKind, TextStyle, Ui, Vec2, pos2, vec2};

use rveg_core::tr;

use crate::icons;

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

// ---- Colors ------------------------------------------------------------------------------------

/// Behind and between the panels.
pub const BG: Color32 = rgb(16, 17, 20);
/// Around the picture of the preview.
pub const STAGE: Color32 = rgb(9, 9, 11);
/// A panel.
pub const PANEL: Color32 = rgb(28, 30, 35);
/// Behind the tabs of a panel.
pub const TABS_BG: Color32 = rgb(21, 22, 26);
/// The headings of the sections.
pub const BAR: Color32 = rgb(37, 39, 46);
/// Menus and windows.
pub const POPUP: Color32 = rgb(33, 35, 41);
/// Buttons: at rest, under the mouse, pressed.
pub const RAISED: Color32 = rgb(47, 50, 58);
pub const HOVER: Color32 = rgb(59, 63, 73);
pub const PRESSED: Color32 = rgb(70, 75, 87);
/// Where something is typed, chosen or measured.
pub const FIELD: Color32 = rgb(18, 19, 23);
/// Separations and outlines.
pub const LINE: Color32 = rgb(54, 57, 66);
/// Around a button.
pub const EDGE: Color32 = rgb(60, 64, 74);

/// Text: plain, what matters, secondary, barely there.
pub const TEXT: Color32 = rgb(208, 211, 219);
pub const BRIGHT: Color32 = rgb(246, 247, 250);
pub const DIM: Color32 = rgb(145, 150, 162);
pub const FAINT: Color32 = rgb(98, 103, 115);

/// What is active or chosen: a line or a mark, and the background of a chosen item.
pub const ACCENT: Color32 = rgb(98, 146, 255);
pub const CHOSEN: Color32 = rgb(52, 88, 176);

/// The playhead and the time it shows.
pub const CURSOR: Color32 = rgb(255, 140, 50);
/// What is aimed at, taken or starred: marks, handles, favorites.
pub const MARK: Color32 = rgb(255, 200, 74);
/// Done, ready, playing.
pub const GOOD: Color32 = rgb(112, 214, 146);
/// To look at; wrong.
pub const WARN: Color32 = rgb(244, 178, 86);
pub const BAD: Color32 = rgb(240, 112, 98);
/// Lit buttons of a track: it has effects, it is silent, it plays alone.
pub const FX: Color32 = rgb(54, 128, 84);
pub const MUTE: Color32 = rgb(196, 70, 62);
pub const SOLO: Color32 = rgb(232, 190, 56);
/// Pictures and sounds: their tracks, their clips.
pub const VIDEO: Color32 = rgb(122, 150, 240);
pub const AUDIO: Color32 = rgb(88, 190, 150);
/// Buses: tracks that sound together.
pub const BUS: Color32 = rgb(178, 142, 236);

/// `color`, seen through.
pub fn faded(color: Color32, opacity: f32) -> Color32 {
    color.gamma_multiply(opacity)
}

// ---- Sizes -------------------------------------------------------------------------------------

/// Text of the interface, of its notes, of what is drawn in tight places.
pub const BODY: f32 = 13.0;
pub const SMALL: f32 = 11.5;
pub const TINY: f32 = 10.5;
/// Height of a button, a field, a row of settings.
pub const ROW: f32 = 22.0;
/// Corners of the buttons and fields.
pub const ROUND: CornerRadius = CornerRadius::same(3);

/// Text drawn by a painter.
pub fn font(size: f32) -> FontId {
    FontId::proportional(size)
}

/// The same, in the bold of the interface.
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

/// A time or a value: digits that keep their place while they change.
pub fn digits(size: f32) -> FontId {
    FontId::monospace(size)
}

// ---- Fonts and style ---------------------------------------------------------------------------

/// Adds the fonts of the interface to egui's own: the one of Windows (Segoe UI), which has every
/// Latin, Greek and Cyrillic letter and digits of one width, and the [`icons`].
pub fn fonts(fonts: &mut egui::FontDefinitions, windows: &std::path::Path) {
    let mut icons = egui::FontData::from_owned(icons::font());
    icons.tweak.scale = 1.24;
    icons.tweak.hinting = Some(false);
    icons.tweak.subpixel_binning = Some(false);
    fonts.font_data.insert("icons".into(), Arc::new(icons));
    let mut load = |name: &str, file: &str| {
        let bytes = std::fs::read(windows.join(file)).ok();
        let found = bytes.is_some();
        if let Some(bytes) = bytes {
            fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_owned(bytes)));
        }
        found
    };
    let (plain, strong) = (load("segoe", "segoeui.ttf"), load("segoe-bold", "seguisb.ttf"));
    // In front of egui's fonts, which stay for the symbols; on a system without them, egui's.
    let base = fonts.families[&FontFamily::Proportional].clone();
    let family = |first: Option<&str>| {
        let mut f: Vec<String> = first.into_iter().map(str::to_owned).collect();
        f.extend(base.iter().cloned());
        // Not first: the height of the lines comes from the first one.
        f.insert(1, "icons".into());
        f
    };
    let text = family(plain.then_some("segoe"));
    fonts.families.insert(FontFamily::Name("bold".into()), family(if strong { Some("segoe-bold") } else { plain.then_some("segoe") }));
    fonts.families.insert(FontFamily::Monospace, if plain { text.clone() } else { family(Some("Hack")) });
    fonts.families.insert(FontFamily::Proportional, text);
}

/// Dresses egui's own widgets.
pub fn apply(ctx: &egui::Context) {
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, font(SMALL)),
            (TextStyle::Body, font(BODY)),
            (TextStyle::Button, font(BODY)),
            (TextStyle::Monospace, digits(BODY)),
            (TextStyle::Heading, bold(15.0)),
        ]
        .into();
        s.drag_value_text_style = TextStyle::Button;
        // Labels are not a text to select: the mouse stays an arrow over them.
        s.interaction.selectable_labels = false;
        s.interaction.tooltip_delay = 0.45;
        s.animation_time = 0.08;

        let sp = &mut s.spacing;
        sp.item_spacing = vec2(6.0, 5.0);
        sp.button_padding = vec2(8.0, 2.0);
        sp.interact_size = vec2(26.0, ROW);
        sp.icon_width = 15.0;
        sp.icon_width_inner = 9.0;
        sp.icon_spacing = 6.0;
        sp.indent = 14.0;
        sp.combo_width = 110.0;
        sp.slider_rail_height = 4.0;
        sp.tooltip_width = 340.0;
        sp.menu_margin = Margin::same(5);
        sp.window_margin = Margin::same(10);
        sp.scroll = egui::style::ScrollStyle::thin();
        sp.scroll.bar_width = 9.0;
        sp.scroll.floating_width = 5.0;
        sp.scroll.floating_allocated_width = 8.0;

        let v = &mut s.visuals;
        v.panel_fill = PANEL;
        v.window_fill = POPUP;
        v.window_stroke = Stroke::new(1.0, rgb(66, 70, 81));
        v.window_corner_radius = CornerRadius::same(5);
        v.menu_corner_radius = CornerRadius::same(4);
        v.popup_shadow = egui::Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(130) };
        v.window_shadow = egui::Shadow { offset: [0, 12], blur: 32, spread: 0, color: Color32::from_black_alpha(150) };
        v.extreme_bg_color = FIELD;
        v.faint_bg_color = rgb(33, 35, 41);
        v.weak_text_color = Some(DIM);
        v.hyperlink_color = ACCENT;
        v.warn_fg_color = WARN;
        v.error_fg_color = BAD;
        v.selection.bg_fill = CHOSEN;
        v.selection.stroke = Stroke::new(1.0, BRIGHT);
        v.slider_trailing_fill = true;
        v.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 0.42 };
        v.indent_has_left_vline = false;
        v.disabled_alpha = 0.42;

        let w = &mut v.widgets;
        let look = |w: &mut egui::style::WidgetVisuals, fill: Color32, line: Color32, text: Color32| {
            (w.weak_bg_fill, w.bg_fill) = (fill, fill);
            w.bg_stroke = Stroke::new(1.0, line);
            w.fg_stroke = Stroke::new(1.0, text);
            w.corner_radius = ROUND;
            w.expansion = 0.0;
        };
        look(&mut w.noninteractive, PANEL, LINE, TEXT);
        look(&mut w.inactive, RAISED, EDGE, TEXT);
        look(&mut w.hovered, HOVER, rgb(86, 91, 105), BRIGHT);
        look(&mut w.active, PRESSED, ACCENT, BRIGHT);
        look(&mut w.open, HOVER, rgb(86, 91, 105), BRIGHT);
    });
}

/// The scrolling part of a panel. Its bar goes in the margin of the panel, and the content keeps
/// the same width whether it shows or not.
pub fn scroll<R>(ui: &mut Ui, key: impl std::hash::Hash + std::fmt::Debug, contents: impl FnOnce(&mut Ui) -> R) -> R {
    let width = ui.available_width();
    let mut rect = ui.available_rect_before_wrap();
    rect.max.x += MARGIN - 2.0;
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        egui::ScrollArea::vertical().id_salt(("scroll", key)).auto_shrink(false).show(ui, |ui| {
            ui.set_width(width - 2.0);
            contents(ui)
        })
    })
    .inner
    .inner
}

/// Around the content of a panel.
pub const MARGIN: f32 = 8.0;

// ---- Text --------------------------------------------------------------------------------------

/// What shows through a transparent picture: squares of two grays.
pub fn checker(painter: &egui::Painter, rect: Rect) {
    const SIDE: f32 = 8.0;
    painter.rect_filled(rect, 0.0, rgb(58, 60, 66));
    let (across, down) = ((rect.width() / SIDE).ceil() as usize, (rect.height() / SIDE).ceil() as usize);
    for (x, y) in (0..down).flat_map(|y| (0..across).map(move |x| (x, y))).filter(|(x, y)| (x + y) % 2 == 0) {
        let at = rect.min + vec2(x as f32, y as f32) * SIDE;
        painter.rect_filled(Rect::from_min_size(at, Vec2::splat(SIDE)).intersect(rect), 0.0, rgb(82, 84, 91));
    }
}

/// A note under a setting: small, set back.
pub fn note(text: impl Into<String>) -> RichText {
    RichText::new(text).size(SMALL).color(DIM)
}

pub fn strong(text: impl Into<String>) -> RichText {
    RichText::new(text).font(bold(BODY)).color(BRIGHT)
}

/// A warning in a sentence, with its sign.
pub fn warning(text: impl std::fmt::Display) -> RichText {
    RichText::new(icons::with(icons::WARNING, text)).color(WARN)
}

/// The name of a setting in a [`grid`], in front of it; in full under the mouse if it is cut.
pub fn name(ui: &mut Ui, text: &str) -> Response {
    let room = ui.data(|d| d.get_temp::<f32>(names_width())).unwrap_or(120.0);
    let galley = cut(ui.painter(), text, font(BODY), DIM, room);
    let whole = !galley.elided;
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x, ROW), Sense::hover());
    ui.painter().galley(pos2(rect.left(), rect.center().y - galley.size().y / 2.0), galley, DIM);
    if whole { resp } else { resp.on_hover_text(text) }
}

fn names_width() -> egui::Id {
    egui::Id::unique("rveg names of the settings")
}

/// A line of text that gives way (…) where there is no room for all of it.
pub fn line(ui: &mut Ui, text: RichText) -> Response {
    ui.add(egui::Label::new(text).truncate())
}

/// Text drawn on one line, cut with "…" beyond `width`.
pub fn cut(painter: &egui::Painter, text: &str, font: FontId, color: Color32, width: f32) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping { max_width: width.max(8.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    painter.layout_job(job)
}

/// What the preview shows when it is not the frame of the playhead, over its picture `img`, framed in
/// `color`.
pub fn caption(ui: &Ui, img: Rect, text: &str, color: Color32) {
    let painter = ui.painter_at(img);
    let galley = cut(&painter, text, font(12.5), BRIGHT, img.width() - 30.0);
    let rect = Rect::from_min_size(img.left_top() + vec2(8.0, 8.0), galley.size() + vec2(14.0, 8.0));
    painter.rect(rect, ROUND, faded(POPUP, 0.92), Stroke::new(1.0, color), StrokeKind::Inside);
    painter.galley(rect.min + vec2(7.0, 4.0), galley, BRIGHT);
}

// ---- Pieces of the panels ----------------------------------------------------------------------

/// What a panel is about: an icon, a name, and what kind of thing it is.
pub fn title(ui: &mut Ui, icon: &str, name: &str, kind: &str) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let y = rect.center().y;
    painter.text(pos2(rect.left() + 10.0, y), Align2::CENTER_CENTER, icon, font(16.0), ACCENT);
    let kind = painter.layout_no_wrap(kind.to_owned(), font(SMALL), DIM);
    let left = rect.left() + 26.0;
    // The kind gives way to the name in a narrow panel.
    let roomy = rect.width() - 26.0 - kind.size().x - 12.0 > 90.0;
    let room = rect.right() - left - if roomy { kind.size().x + 12.0 } else { 0.0 };
    let text = cut(&painter, name, bold(14.5), BRIGHT, room);
    painter.galley(pos2(left, y - text.size().y / 2.0), text, BRIGHT);
    if roomy {
        painter.galley(pos2(rect.right() - kind.size().x - 2.0, y - kind.size().y / 2.0), kind, DIM);
    }
    resp.on_hover_text(name);
}

/// The top of a window (made without egui's own title bar): what it is about, and a cross. `true`
/// when the cross is clicked; `closable`: there is one.
pub fn window_head(ui: &mut Ui, icon: &str, name: &str, closable: bool) -> bool {
    window_head_with(ui, icon, name, closable, 0.0, |_| {})
}

/// The same, with a button of the window before the cross, `width` wide.
pub fn window_head_with(ui: &mut Ui, icon: &str, name: &str, closable: bool, width: f32, button: impl FnOnce(&mut Ui)) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    let painter = ui.painter().clone();
    let y = rect.center().y - 2.0;
    painter.text(pos2(rect.left() + 9.0, y), Align2::CENTER_CENTER, icon, font(15.0), ACCENT);
    let text = cut(&painter, name, bold(14.0), BRIGHT, rect.width() - 56.0 - width);
    painter.galley(pos2(rect.left() + 25.0, y - text.size().y / 2.0), text, BRIGHT);
    // From one side of the window to the other.
    let margin = ui.spacing().window_margin.left as f32;
    painter.with_clip_rect(rect.expand(margin + 2.0)).rect_filled(Rect::from_min_max(pos2(rect.left() - margin, rect.bottom()), pos2(rect.right() + margin, rect.bottom() + 1.0)), 0.0, LINE);
    let cross = Rect::from_center_size(pos2(rect.right() - 9.0, y), Vec2::splat(20.0));
    let closed = closable && {
        let r = ui.interact(cross, ui.scope_id().with("close window"), Sense::click());
        if r.hovered() {
            painter.rect_filled(cross, ROUND, HOVER);
        }
        painter.text(cross.center(), Align2::CENTER_CENTER, icons::CLOSE, font(12.0), if r.hovered() { BRIGHT } else { DIM });
        r.clicked()
    };
    if width > 0.0 {
        let place = Rect::from_center_size(pos2(cross.left() - 6.0 - width / 2.0, y), vec2(width, ROW));
        button(&mut ui.new_child(egui::UiBuilder::new().max_rect(place).layout(egui::Layout::left_to_right(egui::Align::Center))));
    }
    ui.add_space(6.0);
    closed
}

/// Height of a section's heading.
const SECTION: f32 = 23.0;
/// The same with buttons in it.
const SECTION_TALL: f32 = 25.0;

/// The heading of a section, across the panel (`light`: of a part of it). `open`: it folds;
/// `buttons`: the width kept for them at its right end.
fn strip(ui: &mut Ui, text: &str, note: Option<&str>, open: Option<bool>, light: bool, buttons: f32) -> Response {
    ui.add_space(if light { 0.0 } else { 3.0 });
    let sense = if open.is_some() { Sense::click() } else { Sense::hover() };
    let height = if light { ROW } else if buttons > 0.0 { SECTION_TALL } else { SECTION };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), sense);
    let hot = open.is_some() && resp.hovered();
    let painter = ui.painter_at(rect);
    if !light {
        painter.rect_filled(rect, ROUND, if hot { RAISED } else { BAR });
    }
    let y = rect.center().y;
    let mut x = rect.left() + 9.0;
    if let Some(open) = open {
        let left = rect.left() + 11.0;
        painter.text(pos2(left, y), Align2::CENTER_CENTER, if open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT }, font(11.5), if hot { BRIGHT } else { DIM });
        x = left + 11.0;
    }
    let note = note.map(|n| painter.layout_no_wrap(n.to_owned(), font(SMALL), DIM));
    let room = rect.right() - x - 8.0 - buttons - note.as_ref().map_or(0.0, |n| n.size().x + 8.0);
    let color = if hot { BRIGHT } else { TEXT };
    let galley = cut(&painter, text, bold(12.5), color, room);
    painter.galley(pos2(x, y - galley.size().y / 2.0), galley, color);
    if let Some(note) = note {
        painter.galley(pos2(rect.right() - note.size().x - 8.0, y - note.size().y / 2.0), note, DIM);
    }
    if !light {
        ui.add_space(1.0);
    }
    resp
}

/// The heading of a section that is always open.
pub fn section(ui: &mut Ui, text: &str) {
    strip(ui, text, None, None, false, 0.0);
}

/// The heading of a section that folds, with a short `note` at its right end (how many there are,
/// what is set). Returns whether what it introduces is shown. `key`: what it is remembered by.
pub fn fold(ui: &mut Ui, key: impl std::hash::Hash + std::fmt::Debug, text: &str, note: Option<&str>, open_at_first: bool) -> bool {
    folding(ui, egui::Id::unique(("section", key)), open_at_first, |ui, open| strip(ui, text, note, Some(open), false, 0.0))
}

/// A [`fold`] with buttons at the right end of its heading, `width` wide in all: they are there
/// even when it is folded.
pub fn fold_with(ui: &mut Ui, key: impl std::hash::Hash + std::fmt::Debug, text: &str, open_at_first: bool, width: f32, buttons: impl FnOnce(&mut Ui)) -> bool {
    let mut rect = Rect::NOTHING;
    let open = folding(ui, egui::Id::unique(("section", key)), open_at_first, |ui, open| {
        let heading = strip(ui, text, None, Some(open), false, width);
        rect = heading.rect;
        heading
    });
    let place = Rect::from_center_size(pos2(rect.right() - 2.0 - width / 2.0, rect.center().y), vec2(width, ROW));
    let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(place).layout(egui::Layout::left_to_right(egui::Align::Center)));
    inside.spacing_mut().item_spacing.x = 3.0;
    buttons(&mut inside);
    open
}

/// Opens or closes a [`fold`].
pub fn set_fold(ui: &Ui, key: impl std::hash::Hash + std::fmt::Debug, open: bool) {
    ui.data_mut(|d| d.insert_temp(egui::Id::unique(("section", key)), open));
}

/// The same for a part of a section, without the strip behind it.
pub fn subfold(ui: &mut Ui, key: impl std::hash::Hash + std::fmt::Debug, text: &str, open_at_first: bool) -> bool {
    folding(ui, egui::Id::unique(("part", key)), open_at_first, |ui, open| strip(ui, text, None, Some(open), true, 0.0))
}

fn folding(ui: &mut Ui, id: egui::Id, open_at_first: bool, heading: impl FnOnce(&mut Ui, bool) -> Response) -> bool {
    let open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(open_at_first);
    let clicked = heading(ui, open).clicked();
    if clicked {
        ui.data_mut(|d| d.insert_temp(id, !open));
    }
    open ^ clicked
}

/// The heading of one thing of a list (an effect, a layer…): its name and its own buttons, on a
/// strip like those of the sections. `chosen`: the one whose settings are shown.
pub fn heading<R>(ui: &mut Ui, chosen: bool, contents: impl FnOnce(&mut Ui) -> R) -> R {
    ui.add_space(2.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW + 4.0), Sense::hover());
    ui.painter().rect_filled(rect, ROUND, if chosen { CHOSEN } else { BAR });
    let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(3.0, 2.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    inside.spacing_mut().item_spacing.x = 3.0;
    if chosen {
        // Sliders and check boxes that stand out on the blue.
        let v = inside.visuals_mut();
        v.selection.bg_fill = rgb(172, 196, 255);
        v.widgets.inactive.bg_fill = rgb(32, 54, 112);
    }
    contents(&mut inside)
}

/// The name in a [`heading`], cut to leave room for `buttons` after it.
pub fn heading_name(ui: &mut Ui, text: RichText, buttons: usize) -> Response {
    let room = (ui.available_width() - buttons as f32 * (24.0 + ui.spacing().item_spacing.x) - 4.0).max(20.0);
    ui.allocate_ui_with_layout(vec2(room, ROW), egui::Layout::left_to_right(egui::Align::Center), |ui| ui.add(egui::Label::new(text).truncate().sense(Sense::click()))).inner
}

/// The button of an animated setting: a keyframe at the cursor (`on`) or not.
pub fn key(ui: &mut Ui, on: bool, tip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(20.0, ROW), Sense::click());
    let color = if on { MARK } else if resp.hovered() { BRIGHT } else { DIM };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, if on { icons::KEY } else { icons::KEY_OUTLINE }, font(12.0), color);
    resp.on_hover_text(tip)
}

/// A list to choose from, with the same arrow as everywhere else.
pub fn combo(id: impl std::hash::Hash + std::fmt::Debug) -> egui::ComboBox<'static> {
    egui::ComboBox::from_id_salt(id).icon(|ui, rect, visuals, _open| {
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, icons::CHEVRON_DOWN, font(11.0), visuals.text_color());
    })
}

/// The settings of a section: names on the left, all in line from one section to the next.
pub fn grid(ui: &mut Ui, id: &str, f: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    let names = names(ui);
    ui.data_mut(|d| d.insert_temp(names_width(), names));
    ui.scope(|ui| {
        // The sliders take the room there is, between the names and their value.
        for_sliders(ui, width - names - GUTTER);
        egui::Grid::new(id).num_columns(2).min_col_width(names).min_row_height(ROW).spacing([GUTTER, 4.0]).show(ui, f);
    });
}

/// Width of the names of the settings, in the room there is.
pub fn names(ui: &Ui) -> f32 {
    (ui.available_width() * 0.32).clamp(84.0, 148.0).round()
}

/// Between the names and the settings.
const GUTTER: f32 = 10.0;
/// Width of a value: enough for the longest ones ("−100.0 %"), so that what follows them stays in
/// line from one row to the next.
const VALUE: f32 = 70.0;

/// Sliders that leave room, in `width`, for their value and the keyframe buttons.
pub fn for_sliders(ui: &mut Ui, width: f32) {
    ui.spacing_mut().interact_size.x = VALUE;
    ui.spacing_mut().slider_width = (width - VALUE - 60.0).clamp(50.0, 260.0);
}

/// One row of settings outside a [`grid`], in line with those of the grids.
pub fn row<R>(ui: &mut Ui, text: &str, tip: &str, f: impl FnOnce(&mut Ui) -> R) -> R {
    row_with(
        ui,
        |ui| {
            let room = ui.available_width();
            let galley = cut(ui.painter(), text, font(BODY), DIM, room);
            let (rect, resp) = ui.allocate_exact_size(vec2(room, ROW), Sense::hover());
            let tip = if galley.elided { format!("{text}\n{tip}") } else { tip.to_owned() };
            ui.painter().galley(pos2(rect.left(), rect.center().y - galley.size().y / 2.0), galley, DIM);
            if !tip.is_empty() {
                resp.on_hover_text(tip);
            }
        },
        f,
    )
}

/// The same, with something else than a plain name in front (a box to check).
pub fn row_with<R>(ui: &mut Ui, name: impl FnOnce(&mut Ui), f: impl FnOnce(&mut Ui) -> R) -> R {
    let names = names(ui);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(names, ROW), Sense::hover());
        name(&mut ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center))));
        ui.add_space(GUTTER - ui.spacing().item_spacing.x);
        let width = ui.available_width();
        for_sliders(ui, width);
        f(ui)
    })
    .inner
}

/// An "i" to hover: how the panel works, for whoever wonders.
pub fn help(ui: &mut Ui, text: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(20.0, ROW), Sense::hover());
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icons::HELP, font(14.0), if resp.hovered() { BRIGHT } else { FAINT });
    resp.on_hover_text(text)
}

/// A search field with its magnifier, and a cross to empty it. `width`: all of it.
pub fn search(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> Response {
    let id = ui.next_auto_id();
    search_as(ui, id, text, hint, width)
}

/// [`search`] known by its `id`, to give it the keyboard.
pub fn search_as(ui: &mut Ui, id: egui::Id, text: &mut String, hint: &str, width: f32) -> Response {
    let resp = ui.add(egui::TextEdit::singleline(text).id(id).hint_text(RichText::new(hint).color(FAINT)).desired_width(width).margin(Margin { left: 25, right: 22, top: 2, bottom: 2 }).min_size(vec2(60.0, ROW)).align(Align2::LEFT_CENTER));
    let rect = resp.rect;
    ui.painter().text(pos2(rect.left() + 13.0, rect.center().y), Align2::CENTER_CENTER, icons::SEARCH, font(12.5), if resp.has_focus() { TEXT } else { FAINT });
    if !text.is_empty() {
        let cross = Rect::from_center_size(pos2(rect.right() - 12.0, rect.center().y), Vec2::splat(18.0));
        let r = ui.interact(cross, resp.id.with("clear"), Sense::click()).on_hover_cursor(egui::CursorIcon::Default);
        ui.painter().text(cross.center(), Align2::CENTER_CENTER, icons::CLOSE, font(11.0), if r.hovered() { BRIGHT } else { DIM });
        if r.clicked() {
            text.clear();
        }
    }
    resp
}

/// Selects all of a text field: what is typed takes the place of `text`.
pub fn choose_all(ui: &Ui, id: egui::Id, text: &str) {
    let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
    let ends = [0, text.chars().count()].map(egui::text::CCursor::new);
    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(ends[0], ends[1])));
    state.store(ui.ctx(), id);
}

/// Width [`search`] can take while `buttons` icon buttons (or an "i") follow it on the line.
pub fn beside(ui: &Ui, buttons: usize) -> f32 {
    ui.available_width() - buttons as f32 * (26.0 + ui.spacing().item_spacing.x)
}

/// Things side by side, on several rows where there is no room: each stays whole, its text on one
/// line.
pub fn flow<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    ui.horizontal_wrapped(|ui| {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        contents(ui)
    })
}

/// The width of a button with this text.
pub fn button_width(ui: &Ui, text: &str) -> f32 {
    ui.painter().layout_no_wrap(text.to_owned(), font(BODY), TEXT).size().x + 2.0 * ui.spacing().button_padding.x
}

/// A square button with an icon, flat until the mouse comes over it.
pub fn tool(ui: &mut Ui, icon: &str, tip: impl Into<egui::WidgetText>) -> Response {
    tool_if(ui, true, icon, false, tip)
}

/// A [`tool`] that stays lit while `on`.
pub fn toggle(ui: &mut Ui, icon: &str, on: bool, tip: impl Into<egui::WidgetText>) -> Response {
    tool_if(ui, true, icon, on, tip)
}

/// A [`tool`] that may be out of reach.
pub fn tool_if(ui: &mut Ui, enabled: bool, icon: &str, on: bool, tip: impl Into<egui::WidgetText>) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(24.0, ROW), if enabled { Sense::click() } else { Sense::hover() });
    let (fill, color) = match (on, resp.is_pointer_button_down_on(), resp.hovered()) {
        _ if !enabled => (Color32::TRANSPARENT, faded(TEXT, 0.4)),
        (true, _, _) => (CHOSEN, BRIGHT),
        (_, true, _) => (PRESSED, BRIGHT),
        (_, _, true) => (HOVER, BRIGHT),
        _ => (Color32::TRANSPARENT, TEXT),
    };
    ui.painter().rect_filled(rect, ROUND, fill);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon, font(13.5), color);
    resp.on_hover_text(tip)
}

/// A button of a transport bar (play, stop…).
pub fn transport(ui: &mut Ui, icon: &str, on: bool, tip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 24.0), Sense::click());
    let (fill, color) = match (on, resp.is_pointer_button_down_on(), resp.hovered()) {
        (true, _, _) => (CHOSEN, BRIGHT),
        (_, true, _) => (PRESSED, BRIGHT),
        (_, _, true) => (HOVER, BRIGHT),
        _ => (RAISED, TEXT),
    };
    ui.painter().rect_filled(rect, ROUND, fill);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon, font(13.5), color);
    resp.on_hover_text(tip)
}

/// The button a window is there for (export, save, install…).
pub fn main_button(ui: &mut Ui, enabled: bool, text: &str) -> Response {
    let fill = if enabled { CHOSEN } else { RAISED };
    ui.add_enabled(enabled, egui::Button::new(RichText::new(text).font(bold(BODY)).color(BRIGHT)).fill(fill).min_size(vec2(90.0, 26.0)))
}

/// How far something is, in a small button that says it.
pub fn progress_chip(ui: &mut Ui, text: &str, share: f32) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font(SMALL), BRIGHT);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 20.0, ui.available_height().min(17.0)), Sense::click());
    progress_in(ui, rect, if resp.hovered() { HOVER } else { RAISED }, galley, share);
    resp
}

/// How far the work of a window is, in the room there is.
pub fn progress_bar(ui: &mut Ui, text: &str, share: f32) {
    let galley = cut(ui.painter(), text, font(BODY), BRIGHT, ui.available_width() - 12.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    progress_in(ui, rect, FIELD, galley, share);
}

fn progress_in(ui: &Ui, rect: Rect, fill: Color32, text: Arc<egui::Galley>, share: f32) {
    let p = ui.painter();
    p.rect_filled(rect, ROUND, fill);
    p.with_clip_rect(Rect::from_min_size(rect.min, vec2(rect.width() * share.clamp(0.0, 1.0), rect.height()))).rect_filled(rect, ROUND, CHOSEN);
    p.galley(rect.center() - text.size() / 2.0, text, BRIGHT);
}

/// A submenu of settings: it stays open while they are set, until a click elsewhere.
pub fn settings_menu(ui: &mut Ui, text: &str, content: impl FnOnce(&mut Ui)) {
    use egui::containers::menu::{MenuConfig, SubMenuButton};
    let stays = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    SubMenuButton::new(text).config(stays).ui(ui, content);
}

/// Another button beside it, of the same height.
pub fn other_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(text).min_size(vec2(70.0, 26.0)))
}

/// The buttons at the bottom of a window: from the right, the main one first.
pub fn buttons<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> R {
    ui.add_space(10.0);
    let width = ui.available_width();
    ui.allocate_ui_with_layout(vec2(width, 26.0), egui::Layout::right_to_left(egui::Align::Center), contents).inner
}

/// A mode turned on and off, with its icon and its name: a button that stays lit while `on`.
pub fn switch(ui: &mut Ui, icon: &str, text: &str, on: bool) -> Response {
    let mut button = egui::Button::new(if on { RichText::new(icons::with(icon, text)).color(BRIGHT) } else { icons::with(icon, text).into() });
    if on {
        button = button.fill(CHOSEN).stroke(Stroke::new(1.0, CHOSEN));
    }
    // The same frame and the same room around it in a menu bar, whose buttons are flat and tighter.
    let style = ui.style().clone();
    ui.spacing_mut().button_padding = vec2(8.0, 2.0);
    let rest = &mut ui.visuals_mut().widgets.inactive;
    (rest.weak_bg_fill, rest.bg_stroke) = (RAISED, Stroke::new(1.0, EDGE));
    let resp = ui.add(button);
    ui.set_style(style);
    resp
}

/// The text of a menu entry, its key at the right end ("Copy\tCtrl+C").
pub fn entry(text: &str) -> egui::Atoms<'static> {
    let (text, key) = text.split_once('\t').unwrap_or((text, ""));
    let mut atoms = egui::Atoms::new(text.to_owned());
    if !key.is_empty() {
        atoms.push_right(egui::Atom::grow());
        atoms.push_right(RichText::new(format!("   {key}")).size(SMALL).color(DIM));
    }
    atoms
}

/// The title of a tab, in `rect`; `front`: the one whose panel is shown.
pub fn tab(painter: &egui::Painter, rect: Rect, text: &str, front: bool, hot: bool) {
    if front {
        painter.rect_filled(rect, 0.0, PANEL);
        painter.rect_filled(Rect::from_min_size(rect.min, vec2(rect.width(), 2.0)), 0.0, ACCENT);
    } else if hot {
        painter.rect_filled(rect, 0.0, PANEL);
    }
    painter.text(rect.center() + vec2(0.0, 0.5), Align2::CENTER_CENTER, text, font(TAB), if front { BRIGHT } else if hot { TEXT } else { DIM });
}

/// Size of the titles of the tabs, and height of their strip.
pub const TAB: f32 = 12.5;
pub const TABS: f32 = 26.0;

/// A menu opened by an icon.
pub fn menu<R>(ui: &mut Ui, icon: &str, tip: &str, contents: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    let resp = tool(ui, icon, tip);
    egui::Popup::menu(&resp).show(contents).map(|r| r.inner)
}

/// A choice between a few things side by side, in one frame; on several rows where there is no
/// room. Each option: its value, its text, what it means. Returns whether the choice changed.
pub fn choice<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str, &str)]) -> bool {
    let galleys: Vec<_> = options.iter().map(|(_, text, _)| ui.painter().layout_no_wrap((*text).to_owned(), font(BODY), TEXT)).collect();
    let most = ui.available_size_before_wrap().x.max(40.0);
    let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
    let mut x = 0.0;
    for (i, g) in galleys.iter().enumerate() {
        let w = g.size().x + 18.0;
        if x + w > most && x > 0.0 {
            rows.push(Vec::new());
            x = 0.0;
        }
        x += w;
        rows.last_mut().expect("a row").push(i);
    }
    let mut changed = false;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        for row in rows {
            let width: f32 = row.iter().map(|&i| galleys[i].size().x + 18.0).sum();
            let (rect, _) = ui.allocate_exact_size(vec2(width, ROW), Sense::hover());
            ui.painter().rect(rect, ROUND, FIELD, Stroke::new(1.0, LINE), StrokeKind::Inside);
            let mut x = rect.left();
            for i in row {
                let (option, _, tip) = options[i];
                let r = Rect::from_min_size(pos2(x, rect.top()), vec2(galleys[i].size().x + 18.0, ROW));
                x = r.right();
                let resp = ui.interact(r, ui.scope_id().with(("choice", options[0].1, i)), Sense::click());
                let on = *value == option;
                let color = if on || resp.hovered() { BRIGHT } else { DIM };
                if on || resp.hovered() {
                    ui.painter().rect_filled(r.shrink(2.0), CornerRadius::same(2), if on { CHOSEN } else { RAISED });
                }
                ui.painter().galley_with_override_text_color(r.center() - galleys[i].size() / 2.0, galleys[i].clone(), color);
                let resp = if tip.is_empty() { resp } else { resp.on_hover_text(tip) };
                if resp.clicked() && !on {
                    *value = option;
                    changed = true;
                }
            }
        }
    });
    changed
}

/// The width of a [`choice`] between these, on one row.
pub fn choice_width<T>(ui: &Ui, options: &[(T, &str, &str)]) -> f32 {
    options.iter().map(|(_, text, _)| ui.painter().layout_no_wrap((*text).to_owned(), font(BODY), TEXT).size().x + 18.0).sum()
}

/// What a "Save as preset…" menu shows: a name, the button, and a warning when the name is `taken`.
/// `suggestion` is proposed when the menu opens, selected, ready to be typed over (`draft` and
/// `last_frame`: what is remembered in between). Returns the name when it is to be saved.
pub fn name_menu(ui: &mut Ui, draft: &mut String, last_frame: &mut u64, suggestion: &str, taken: impl FnOnce(&str) -> bool) -> Option<String> {
    let frame = crate::windows::frame(ui.ctx());
    let fresh = *last_frame + 1 < frame;
    *last_frame = frame;
    if fresh {
        *draft = suggestion.to_owned();
    }
    // The whole of the name proposed, if it is not endless.
    let width = (ui.painter().layout_no_wrap(suggestion.to_owned(), font(BODY), TEXT).size().x + 20.0).clamp(230.0, 400.0);
    egui::Frame::NONE.inner_margin(Margin::same(4)).show(ui, |ui| {
        ui.set_width(width);
        ui.label(note(tr!("Name of the preset:")));
        // A menu takes the frames away.
        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0, LINE);
        let output = egui::TextEdit::singleline(draft).desired_width(width).margin(Margin::symmetric(6, 3)).show(ui);
        if fresh {
            output.response.request_focus();
            let mut state = output.state.clone();
            // From the end to the start: a name too long shows how it begins.
            let all = egui::text_selection::CCursorRange::two(egui::text::CCursor::new(draft.chars().count()), egui::text::CCursor::new(0));
            state.cursor.set_char_range(Some(all));
            state.store(ui.ctx(), output.response.id);
        }
        let name = draft.trim().to_owned();
        let enter = output.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if taken(&name) {
            ui.label(warning(tr!("A preset of this name exists: it will be replaced")));
        }
        ui.add_space(4.0);
        let clicked = ui.allocate_ui_with_layout(vec2(width, 26.0), egui::Layout::right_to_left(egui::Align::Center), |ui| main_button(ui, !name.is_empty(), tr!("Save")).clicked()).inner;
        if !name.is_empty() && (clicked || enter) {
            ui.close();
            return Some(name);
        }
        None
    })
    .inner
}

/// An empty panel: what will be there, and how to begin.
pub fn empty(ui: &mut Ui, icon: &str, text: &str) {
    ui.add_space(18.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(icon).size(26.0).color(FAINT));
        ui.add_space(2.0);
        ui.label(RichText::new(text).color(DIM));
    });
}

/// A small label over a picture; `anchor`: the point it hangs from. Returns its rectangle.
pub fn badge(painter: &egui::Painter, anchor: egui::Pos2, align: Align2, text: &str, color: Color32) -> Rect {
    let galley = painter.layout_no_wrap(text.to_owned(), font(TINY), color);
    let rect = align.anchor_size(anchor, galley.size() + vec2(8.0, 3.0));
    painter.rect_filled(rect, CornerRadius::same(2), Color32::from_black_alpha(190));
    painter.galley(rect.min + vec2(4.0, 1.5), galley, color);
    rect
}

/// A small button drawn by a painter (FX, M and S of a track): `lit` with its color.
pub fn small_key(painter: &egui::Painter, rect: Rect, text: &str, lit: Option<Color32>, hot: bool) {
    painter.rect_filled(rect, ROUND, lit.unwrap_or(if hot { PRESSED } else { HOVER }));
    let color = match lit {
        Some(SOLO) => FIELD,
        Some(_) => BRIGHT,
        None => TEXT,
    };
    painter.text(rect.center(), Align2::CENTER_CENTER, text, font(11.0), color);
}

/// A vertical line of `width` whole pixels: a thin stroke between two pixels would be blurred.
pub fn vline(painter: &egui::Painter, x: f32, y: egui::Rangef, width: f32, color: Color32) {
    let left = (x - width / 2.0).round();
    painter.rect_filled(Rect::from_x_y_ranges(left..=left + width, y), CornerRadius::ZERO, color);
}

/// The playhead: its line over `y`, and its head at the top. `hot`: the mouse can take it.
/// `behind`: from this height down, it is in the background, to show what it is on.
pub fn playhead(painter: &egui::Painter, x: f32, y: egui::Rangef, hot: bool, behind: Option<f32>) {
    let x = x.round();
    if hot {
        vline(painter, x, y, 8.0, faded(CURSOR, 0.22));
    }
    let color = if hot { rgb(255, 178, 104) } else { CURSOR };
    match behind {
        Some(from) => {
            vline(painter, x, (y.min..=from).into(), 2.0, color);
            vline(painter, x, (from..=y.max).into(), 2.0, faded(color, 0.25));
        }
        None => vline(painter, x, y, 2.0, color),
    }
    let (w, top) = (if hot { 7.0 } else { 6.0 }, y.min);
    painter.add(egui::Shape::convex_polygon(vec![pos2(x - w, top), pos2(x + w, top), pos2(x + w, top + w * 0.9), pos2(x, top + w * 1.9), pos2(x - w, top + w * 0.9)], color, Stroke::NONE));
}

/// A few words beside the mouse while something is changed, at `pos`.
pub fn tip_at(painter: &egui::Painter, pos: egui::Pos2, text: String, color: Color32) {
    let galley = painter.layout_no_wrap(text, font(12.5), color);
    painter.rect(Rect::from_min_size(pos - vec2(8.0, 4.0), galley.size() + vec2(16.0, 8.0)), ROUND, faded(POPUP, 0.95), Stroke::new(1.0, LINE), StrokeKind::Outside);
    painter.galley(pos, galley, color);
}

/// What follows the mouse while something is dragged.
pub fn dragged(ui: &mut Ui, icon: &str, name: &str) {
    let text = icons::with(icon, name);
    let size = ui.painter().layout_no_wrap(text.clone(), font(12.5), BRIGHT).size() + vec2(16.0, 9.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    dragged_at(ui.painter(), rect.min, &text);
}

/// The same, drawn at `pos`.
pub fn dragged_at(painter: &egui::Painter, pos: egui::Pos2, text: &str) {
    let galley = painter.layout_no_wrap(text.to_owned(), font(12.5), BRIGHT);
    painter.rect(Rect::from_min_size(pos, galley.size() + vec2(16.0, 9.0)), ROUND, faded(POPUP, 0.94), Stroke::new(1.0, MARK), StrokeKind::Inside);
    painter.galley(pos + vec2(8.0, 4.5), galley, BRIGHT);
}

/// The outline of a tile's picture: `hot` under the mouse, `chosen`.
pub fn tile_outline(painter: &egui::Painter, rect: Rect, hot: bool, chosen: bool) {
    let stroke = if chosen {
        Stroke::new(2.0, ACCENT)
    } else if hot {
        Stroke::new(2.0, MARK)
    } else {
        Stroke::new(1.0, Color32::from_white_alpha(22))
    };
    painter.rect_stroke(rect, CornerRadius::same(2), stroke, StrokeKind::Inside);
}

/// Columns of tiles in the room there is: how many, and the width of each.
pub fn columns(ui: &Ui, least: f32, most: f32) -> (usize, f32) {
    let room = ui.available_width();
    let n = ((room + TILE_GAP) / (least + TILE_GAP)).floor().max(1.0);
    (n as usize, ((room - TILE_GAP * (n - 1.0)) / n).floor().clamp(60.0, most))
}

/// Between two tiles.
pub const TILE_GAP: f32 = 8.0;
