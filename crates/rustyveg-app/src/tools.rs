//! The timeline's edit tools, as in Vegas Pro: Normal (and its modes: shuffle, slip, slide,
//! time stretch, split trim), Envelope, Selection and Zoom. They are chosen in the toolbar at the
//! bottom left of the timeline, in the Edit menu, or with
//! D / Shift+D / Ctrl+D (each has its key in the other shortcut profiles, see `keys`).
//!
//! Better than Vegas:
//! - the mouse cursor shows the active tool, and in the Normal tool the action the held keys
//!   give (Alt: slip, Ctrl + Alt: slide…) before anything is pressed;
//! - the Zoom tool zooms the height of the tracks under its rectangle as well as the time;
//! - the Selection tool moves what it selected without switching tools;
//! - the time stretch mode stretches the sound together with its picture, and works from both
//!   edges;
//! - split trim removes what the drag covers on either side of the cut, closing the gap when
//!   rippling.
//!
//! The icons are drawn from one vector description, used both for the toolbar (egui shapes) and
//! for the mouse cursors (rasterized here, with an outline that reads on any background).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use eframe::egui::{self, Color32, CursorIcon, Pos2, Rect, Shape, Stroke, pos2, vec2};
use rveg_core::i18n::{n_, tr, trc};
use rveg_core::tr;

use crate::app::State;
use crate::keys::{self, Cmd};
use crate::theme;

/// The four tools of the toolbar.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Tool {
    #[default]
    Normal,
    Envelope,
    Selection,
    Zoom,
}

/// What the Normal tool does with an event (its drop-down list).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    #[default]
    Normal,
    Shuffle,
    Slip,
    Slide,
    Stretch,
    SplitTrim,
}

impl Tool {
    pub const ALL: [Tool; 4] = [Tool::Normal, Tool::Envelope, Tool::Selection, Tool::Zoom];

    /// The shortcut that chooses it.
    fn cmd(self) -> Cmd {
        match self {
            Tool::Normal => Cmd::NormalTool,
            Tool::Envelope => Cmd::ToolEnvelope,
            Tool::Selection => Cmd::ToolSelection,
            Tool::Zoom => Cmd::ToolZoom,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Tool::Normal => trc("edit tool", "Normal"),
            Tool::Envelope => trc("edit tool", "Envelope"),
            Tool::Selection => trc("edit tool", "Selection"),
            Tool::Zoom => trc("edit tool", "Zoom"),
        }
    }

    /// What the tool does (tooltip, status bar).
    pub fn help(self) -> &'static str {
        tr(match self {
            Tool::Normal => n_("Drag: move · edges: trim · Ctrl + edge: time stretch · Alt: slip · Ctrl + Alt: slide. The arrow on the right gives the other modes."),
            Tool::Envelope => n_("Only the envelopes change, the events stay locked. Drag a rectangle to select points, then drag one of them to move them all · Delete removes them."),
            Tool::Selection => n_("Drag a rectangle to select events across tracks; right-click while dragging: rectangle, time range on all tracks, or whole tracks · Ctrl adds · drag a selected event to move the selection."),
            Tool::Zoom => n_("Drag a rectangle: zoom on that time and on those tracks · click: zoom in · right-click or Alt + click: zoom out."),
        })
    }

    /// The tool `step` places further in the toolbar (D: +1, Shift+D: −1), in a loop.
    pub fn cycle(self, step: isize) -> Tool {
        let i = Tool::ALL.iter().position(|t| *t == self).unwrap_or(0) as isize;
        Tool::ALL[(i + step).rem_euclid(Tool::ALL.len() as isize) as usize]
    }

    pub fn glyph(self) -> Glyph {
        match self {
            Tool::Normal => Glyph::Arrow,
            Tool::Envelope => Glyph::Envelope,
            Tool::Selection => Glyph::Selection,
            Tool::Zoom => Glyph::ZoomIn,
        }
    }
}

impl Mode {
    pub const ALL: [Mode; 6] = [Mode::Normal, Mode::Shuffle, Mode::Slip, Mode::Slide, Mode::Stretch, Mode::SplitTrim];

    /// The shortcut that chooses it.
    fn cmd(self) -> Cmd {
        match self {
            Mode::Normal => Cmd::NormalTool,
            Mode::Shuffle => Cmd::ToolShuffle,
            Mode::Slip => Cmd::ToolSlip,
            Mode::Slide => Cmd::ToolSlide,
            Mode::Stretch => Cmd::ToolStretch,
            Mode::SplitTrim => Cmd::ToolRazor,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Normal => trc("edit tool", "Normal"),
            Mode::Shuffle => trc("edit tool", "Shuffle"),
            Mode::Slip => trc("edit tool", "Slip"),
            Mode::Slide => trc("edit tool", "Slide"),
            Mode::Stretch => trc("edit tool", "Time stretch/compress"),
            Mode::SplitTrim => trc("edit tool", "Split trim"),
        }
    }

    pub fn help(self) -> &'static str {
        if self == Mode::Normal {
            return Tool::Normal.help();
        }
        tr(match self {
            Mode::Shuffle => n_("Drag an event to another cut: the clips change order, with no gap · edges: ripple trim."),
            Mode::Slip => n_("Drag an event: its media moves under it, the event stays · drag an edge: the media follows the edge (slip trim)."),
            Mode::Slide => n_("Drag an event: it slides over its media and its neighbors follow · drag a cut or a crossfade: rolling edit."),
            Mode::Stretch => n_("Drag an edge: the same content over a new length (the playback rate changes), picture and sound together · drag an event: move."),
            _ => n_("Click: split at the mouse · drag: split there and remove what the mouse covers, on either side."),
        })
    }

    pub fn glyph(self) -> Glyph {
        match self {
            Mode::Normal => Glyph::Arrow,
            Mode::Shuffle => Glyph::Shuffle,
            Mode::Slip => Glyph::Slip,
            Mode::Slide => Glyph::Slide,
            Mode::Stretch => Glyph::Stretch,
            Mode::SplitTrim => Glyph::SplitTrim,
        }
    }
}

/// Name of what is active: the tool, or the Normal tool's mode.
pub fn active_name(tool: Tool, mode: Mode) -> &'static str {
    if tool == Tool::Normal { mode.name() } else { tool.name() }
}

pub fn active_help(tool: Tool, mode: Mode) -> &'static str {
    if tool == Tool::Normal { mode.help() } else { tool.help() }
}

/// Accent of the active tool (the yellow of the timeline's handles).
pub const ACCENT: Color32 = theme::MARK;

/// A menu entry with an icon on its left.
fn glyph_item(ui: &mut egui::Ui, g: Glyph, text: &str, on: bool, shortcut: String) -> egui::Response {
    let id = egui::IdSalt::new(("tool glyph", text));
    let r = egui::Button::selectable(on, (egui::Atom::custom(id, vec2(14.0, 14.0)), text)).shortcut_text(shortcut).atom_ui(ui);
    if let Some(rect) = r.rect(id) {
        paint_glyph(ui.painter(), rect, g, if on { theme::BRIGHT } else { theme::TEXT });
    }
    r.response
}

/// The Normal tool's modes, then the other tools (Edit menu, and the toolbar's list).
pub fn tool_menu(ui: &mut egui::Ui, st: &mut State) {
    ui.set_min_width(230.0);
    for mode in Mode::ALL {
        let on = st.tool == Tool::Normal && st.mode == mode;
        if glyph_item(ui, mode.glyph(), mode.name(), on, keys::key_of(mode.cmd())).on_hover_text(mode.help()).clicked() {
            st.set_tool(Tool::Normal, mode);
            ui.close();
        }
    }
    ui.separator();
    for tool in [Tool::Envelope, Tool::Selection, Tool::Zoom] {
        if glyph_item(ui, tool.glyph(), tool.name(), st.tool == tool, keys::key_of(tool.cmd())).on_hover_text(tool.help()).clicked() {
            st.set_tool(tool, st.mode);
            ui.close();
        }
    }
    ui.separator();
    if ui.add(egui::Button::new(tr!("Next tool")).shortcut_text(keys::key_of(Cmd::NextTool))).clicked() {
        st.set_tool(st.tool.cycle(1), st.mode);
        ui.close();
    }
    if ui.add(egui::Button::new(tr!("Previous tool")).shortcut_text(keys::key_of(Cmd::PrevTool))).clicked() {
        st.set_tool(st.tool.cycle(-1), st.mode);
        ui.close();
    }
}

/// The timeline's toolbar, in `rect` (bottom left, under the track headers): the Normal tool
/// with the list of its modes, then the Envelope, Selection and Zoom tools.
pub fn toolbar(ui: &mut egui::Ui, rect: Rect, st: &mut State) {
    // Other editors go straight to a tool: each has its key, in the menu.
    let keys_hint = match (keys::key_of(Cmd::NextTool), keys::key_of(Cmd::PrevTool), keys::key_of(Cmd::NormalTool)) {
        (next, prev, normal) if !next.is_empty() && !prev.is_empty() && !normal.is_empty() => {
            format!("\n\n{}", tr!("{next}: next tool · {prev}: previous tool · {normal}: Normal tool", next = next, prev = prev, normal = normal))
        }
        _ => String::new(),
    };
    // A child that takes no room in the timeline's layout (already all allocated).
    let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(4.0, 1.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.spacing_mut().button_padding = vec2(3.0, 1.0);
        let button = |ui: &mut egui::Ui, g: Glyph, on: bool| {
            let id = egui::IdSalt::new(("toolbar", g));
            let r = egui::Button::selectable(on, egui::Atom::custom(id, vec2(14.0, 14.0))).atom_ui(ui);
            if let Some(rect) = r.rect(id) {
                paint_glyph(ui.painter(), rect, g, if on { theme::BRIGHT } else { theme::TEXT });
            }
            r.response
        };
        let normal = st.tool == Tool::Normal;
        let r = button(ui, st.mode.glyph(), normal).on_hover_text(format!("{} — {}\n\n{}", Tool::Normal.name(), st.mode.name(), st.mode.help()));
        if r.clicked() {
            st.set_tool(Tool::Normal, st.mode);
        }
        r.context_menu(|ui| tool_menu(ui, st));
        // The modes, in a list that opens upward.
        let id = egui::IdSalt::new("toolbar modes");
        let list = egui::Button::selectable(false, egui::Atom::custom(id, vec2(7.0, 14.0))).atom_ui(ui);
        if let Some(r) = list.rect(id) {
            let c = r.center();
            ui.painter().add(Shape::convex_polygon(vec![pos2(c.x - 3.5, c.y + 2.0), pos2(c.x + 3.5, c.y + 2.0), pos2(c.x, c.y - 2.0)], ui.visuals().text_color(), Stroke::NONE));
        }
        let list = list.response.on_hover_text(tr!("Modes of the Normal tool"));
        egui::Popup::menu(&list).align(egui::RectAlign::TOP_START).show(|ui| tool_menu(ui, st));
        for tool in [Tool::Envelope, Tool::Selection, Tool::Zoom] {
            if button(ui, tool.glyph(), st.tool == tool).on_hover_text(format!("{}\n\n{}{keys_hint}", keys::with_key(tool.name(), tool.cmd()), tool.help())).clicked() {
                st.set_tool(tool, st.mode);
            }
        }
        let name = active_name(st.tool, st.mode);
        ui.add(egui::Label::new(egui::RichText::new(name).size(theme::SMALL).color(if st.tool == Tool::Normal && st.mode == Mode::Normal { theme::DIM } else { theme::MARK })).truncate())
            .on_hover_text(format!("{}{keys_hint}", active_help(st.tool, st.mode)));
    }
}

// ---- Icons -----------------------------------------------------------------------------------

/// An icon, drawn in a 16 × 16 box.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Glyph {
    Arrow,
    /// Two-way horizontal arrow: the base of the edge cursors.
    Resize,
    Envelope,
    Selection,
    ZoomIn,
    ZoomOut,
    Shuffle,
    Slip,
    Slide,
    Stretch,
    SplitTrim,
}

/// Shape of an icon, coordinates in its 16 × 16 box.
enum Prim {
    /// Filled convex polygon.
    Poly(Vec<Pos2>),
    /// Segment of width `w`.
    Line(Pos2, Pos2, f32),
    /// Circle outline of width `w`.
    Ring(Pos2, f32, f32),
    /// Filled circle.
    Disc(Pos2, f32),
    /// Dashed rectangle outline of width `w`.
    Dashed(Rect, f32),
}

const W: f32 = 1.6;

/// Segment from `a` to `b` ending in an arrowhead at `b`.
fn arrow(out: &mut Vec<Prim>, a: Pos2, b: Pos2) {
    let d = (b - a).normalized();
    let n = vec2(-d.y, d.x);
    let back = b - d * 3.4;
    out.push(Prim::Line(a, back + d * 0.5, W));
    out.push(Prim::Poly(vec![b, back + n * 2.6, back - n * 2.6]));
}

fn prims(g: Glyph) -> Vec<Prim> {
    let p = pos2;
    let mut v = Vec::new();
    match g {
        Glyph::Arrow => {
            // The pointer: a head and a tail, both convex.
            v.push(Prim::Poly(vec![p(3.0, 1.0), p(3.0, 14.0), p(13.0, 10.0)]));
            v.push(Prim::Poly(vec![p(6.0, 10.6), p(8.4, 9.8), p(11.2, 14.6), p(8.8, 15.6)]));
        }
        Glyph::Resize => {
            // The edge (two bars) and the two ways it goes.
            arrow(&mut v, p(9.6, 8.0), p(15.8, 8.0));
            arrow(&mut v, p(6.4, 8.0), p(0.2, 8.0));
            v.push(Prim::Line(p(6.6, 3.0), p(6.6, 13.0), W));
            v.push(Prim::Line(p(9.4, 3.0), p(9.4, 13.0), W));
        }
        Glyph::Envelope => {
            let pts = [p(1.5, 12.5), p(5.5, 6.0), p(10.0, 9.5), p(14.5, 3.0)];
            for w in pts.windows(2) {
                v.push(Prim::Line(w[0], w[1], W));
            }
            for q in pts {
                v.push(Prim::Disc(q, 1.9));
            }
        }
        Glyph::Selection => {
            v.push(Prim::Dashed(Rect::from_min_max(p(2.0, 3.0), p(14.0, 13.0)), W));
        }
        Glyph::ZoomIn | Glyph::ZoomOut => {
            v.push(Prim::Ring(p(6.5, 6.5), 4.6, W));
            v.push(Prim::Line(p(10.0, 10.0), p(14.5, 14.5), 2.6));
            v.push(Prim::Line(p(4.3, 6.5), p(8.7, 6.5), W));
            if g == Glyph::ZoomIn {
                v.push(Prim::Line(p(6.5, 4.3), p(6.5, 8.7), W));
            }
        }
        Glyph::Shuffle => {
            arrow(&mut v, p(1.5, 5.0), p(14.5, 5.0));
            arrow(&mut v, p(14.5, 11.0), p(1.5, 11.0));
        }
        Glyph::Slip => {
            // The event's edges stay; the media moves between them.
            for (x, dx) in [(1.5, 2.4), (14.5, -2.4)] {
                v.push(Prim::Line(p(x, 2.0), p(x, 14.0), W));
                v.push(Prim::Line(p(x, 2.0), p(x + dx, 2.0), W));
                v.push(Prim::Line(p(x, 14.0), p(x + dx, 14.0), W));
            }
            arrow(&mut v, p(8.0, 8.0), p(12.6, 8.0));
            arrow(&mut v, p(8.0, 8.0), p(3.4, 8.0));
        }
        Glyph::Slide => {
            // The event moves between its neighbors.
            v.push(Prim::Poly(vec![p(5.5, 4.0), p(10.5, 4.0), p(10.5, 12.0), p(5.5, 12.0)]));
            arrow(&mut v, p(4.5, 8.0), p(0.5, 8.0));
            arrow(&mut v, p(11.5, 8.0), p(15.5, 8.0));
        }
        Glyph::Stretch => {
            // A spring between two edges.
            v.push(Prim::Line(p(1.5, 3.0), p(1.5, 13.0), W));
            v.push(Prim::Line(p(14.5, 3.0), p(14.5, 13.0), W));
            let zig = [p(1.5, 8.0), p(3.5, 4.5), p(5.6, 11.5), p(7.8, 4.5), p(10.0, 11.5), p(12.2, 4.5), p(14.5, 8.0)];
            for w in zig.windows(2) {
                v.push(Prim::Line(w[0], w[1], 1.3));
            }
        }
        Glyph::SplitTrim => {
            // The cut, and what goes to one side of it.
            v.push(Prim::Line(p(5.0, 3.5), p(5.0, 12.5), W));
            v.push(Prim::Poly(vec![p(2.6, 0.8), p(7.4, 0.8), p(5.0, 4.0)]));
            v.push(Prim::Poly(vec![p(2.6, 15.2), p(7.4, 15.2), p(5.0, 12.0)]));
            arrow(&mut v, p(5.0, 8.0), p(15.0, 8.0));
        }
    }
    v
}

/// Draws icon `g` in `rect` (square) with egui shapes.
pub fn paint_glyph(painter: &egui::Painter, rect: Rect, g: Glyph, color: Color32) {
    let k = rect.width() / 16.0;
    let at = |q: Pos2| rect.min + q.to_vec2() * k;
    for prim in prims(g) {
        match prim {
            Prim::Poly(pts) => {
                painter.add(Shape::convex_polygon(pts.into_iter().map(at).collect(), color, Stroke::NONE));
            }
            Prim::Line(a, b, w) => {
                painter.line_segment([at(a), at(b)], Stroke::new(w * k, color));
            }
            Prim::Ring(c, r, w) => {
                painter.circle_stroke(at(c), r * k, Stroke::new(w * k, color));
            }
            Prim::Disc(c, r) => {
                painter.circle_filled(at(c), r * k, color);
            }
            Prim::Dashed(r, w) => {
                let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()].map(at);
                painter.extend(Shape::dashed_line(&corners, Stroke::new(w * k, color), 2.2 * k, 1.6 * k));
            }
        }
    }
}

// ---- Mouse cursors ----------------------------------------------------------------------------

/// Signed distance (negative inside) from `q` to a shape, in its box's units.
fn distance(prim: &Prim, q: Pos2) -> f32 {
    match prim {
        Prim::Poly(pts) => {
            // Convex: the largest distance to the lines of its sides, outward normals.
            let area: f32 = pts.iter().zip(pts.iter().cycle().skip(1)).map(|(a, b)| a.x * b.y - b.x * a.y).sum();
            let sign = if area >= 0.0 { 1.0 } else { -1.0 };
            pts.iter()
                .zip(pts.iter().cycle().skip(1))
                .map(|(a, b)| {
                    let d = (*b - *a).normalized();
                    let n = vec2(d.y, -d.x) * sign;
                    (q - *a).dot(n)
                })
                .fold(f32::NEG_INFINITY, f32::max)
        }
        Prim::Line(a, b, w) => {
            let ab = *b - *a;
            let t = ((q - *a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
            (q - (*a + ab * t)).length() - w / 2.0
        }
        Prim::Ring(c, r, w) => ((q - *c).length() - r).abs() - w / 2.0,
        Prim::Disc(c, r) => (q - *c).length() - r,
        Prim::Dashed(r, w) => {
            let inside = r.contains(q);
            let edge = if inside { (q.x - r.left()).min(r.right() - q.x).min(q.y - r.top()).min(r.bottom() - q.y) } else { r.distance_to_pos(q) };
            // Along the nearest side: dash or gap.
            let along = if (q.y - r.top()).abs().min((q.y - r.bottom()).abs()) < (q.x - r.left()).abs().min((q.x - r.right()).abs()) { q.x - r.left() } else { q.y - r.top() };
            if along.rem_euclid(3.8) > 2.2 { f32::INFINITY } else { edge - w / 2.0 }
        }
    }
}

/// A layer of a cursor: an icon, its place and size (16-box units → pixels of a 32 px cursor),
/// and its color.
struct Layer {
    glyph: Glyph,
    offset: Pos2,
    scale: f32,
    fill: [u8; 3],
}

/// Accent of the badges.
const BADGE: [u8; 3] = [ACCENT.r(), ACCENT.g(), ACCENT.b()];

fn rasterize(layers: &[Layer], size: u32) -> Vec<u8> {
    const SUB: u32 = 4;
    const OUTLINE: f32 = 1.2;
    let k = size as f32 / 32.0;
    let shapes: Vec<(Vec<Prim>, &Layer)> = layers.iter().map(|l| (prims(l.glyph), l)).collect();
    let mut out = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0.0f32; 4];
            for sy in 0..SUB {
                for sx in 0..SUB {
                    let q = pos2((x as f32 + (sx as f32 + 0.5) / SUB as f32) / k, (y as f32 + (sy as f32 + 0.5) / SUB as f32) / k);
                    // The last layer that covers the sample wins: its fill, or the dark outline
                    // around it.
                    let mut color: Option<[f32; 3]> = None;
                    for (prims, layer) in &shapes {
                        let local = pos2((q.x - layer.offset.x) / layer.scale, (q.y - layer.offset.y) / layer.scale);
                        let d = prims.iter().map(|p| distance(p, local)).fold(f32::INFINITY, f32::min) * layer.scale;
                        if d <= 0.0 {
                            color = Some(layer.fill.map(f32::from));
                        } else if d <= OUTLINE {
                            color = Some([12.0, 12.0, 14.0]);
                        }
                    }
                    if let Some(c) = color {
                        acc[0] += c[0];
                        acc[1] += c[1];
                        acc[2] += c[2];
                        acc[3] += 1.0;
                    }
                }
            }
            let i = ((y * size + x) * 4) as usize;
            if acc[3] > 0.0 {
                // Straight alpha: the color of the covered part, its coverage.
                out[i] = (acc[0] / acc[3]).round() as u8;
                out[i + 1] = (acc[1] / acc[3]).round() as u8;
                out[i + 2] = (acc[2] / acc[3]).round() as u8;
                out[i + 3] = (acc[3] / (SUB * SUB) as f32 * 255.0).round() as u8;
            }
        }
    }
    out
}

/// A cursor's pixels (RGBA, `size` × `size`): `base` in white, `badge` in yellow at its bottom right.
fn cursor_rgba(base: Glyph, badge: Option<Glyph>, size: u32) -> Vec<u8> {
    let base_layer = match base {
        Glyph::Resize => Layer { glyph: base, offset: pos2(0.0, 2.0), scale: 1.25, fill: [255; 3] },
        Glyph::ZoomIn | Glyph::ZoomOut => Layer { glyph: base, offset: pos2(0.0, 0.0), scale: 1.6, fill: [255; 3] },
        _ => Layer { glyph: base, offset: pos2(-1.0, 0.0), scale: 1.15, fill: [255; 3] },
    };
    let mut layers = vec![base_layer];
    if let Some(g) = badge {
        layers.push(Layer { glyph: g, offset: pos2(15.5, 15.5), scale: 1.0, fill: BADGE });
    }
    rasterize(&layers, size)
}

/// Rasterized cursors, by base, badge and size (pixels).
type CursorCache = Mutex<HashMap<(Glyph, Option<Glyph>, u32), Arc<[u8]>>>;

/// Shows a tool cursor over the timeline for this frame: `base` (arrow, two-way arrow for an
/// edge, or magnifier) with the `badge` of the tool or action at its bottom right.
pub fn set_cursor(ctx: &egui::Context, base: Glyph, badge: Option<Glyph>) {
    static CACHE: OnceLock<CursorCache> = OnceLock::new();
    let size = ((32.0 * ctx.pixels_per_point()).round() as u32).clamp(32, 96);
    // Where the click lands: the arrow's tip, the middle of the two-way arrow, the lens.
    let hotspot = match base {
        Glyph::Resize => pos2(10.0, 12.0),
        Glyph::ZoomIn | Glyph::ZoomOut => pos2(6.5 * 1.6, 6.5 * 1.6),
        _ => pos2(2.45, 1.15),
    };
    let rgba = {
        let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        cache.entry((base, badge, size)).or_insert_with(|| cursor_rgba(base, badge, size).into()).clone()
    };
    let k = size as f32 / 32.0;
    ctx.set_cursor_image(Some(egui::CustomCursorImage { rgba, size: [size as u16; 2], hotspot: [(hotspot.x * k).round() as u16, (hotspot.y * k).round() as u16] }));
    // Where custom cursors are not available.
    ctx.set_cursor_icon(match base {
        Glyph::Resize => CursorIcon::ResizeHorizontal,
        Glyph::ZoomIn => CursorIcon::ZoomIn,
        Glyph::ZoomOut => CursorIcon::ZoomOut,
        _ => CursorIcon::Default,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// To look at the cursors: `CURSOR_DUMP=<folder> cargo test -p rustyveg-app dump_cursors -- --ignored`
    /// writes them as raw 64 × 64 RGBA.
    #[test]
    #[ignore]
    fn dump_cursors() {
        let dir = std::env::var("CURSOR_DUMP").expect("CURSOR_DUMP");
        let all = [
            (Glyph::Arrow, None),
            (Glyph::Arrow, Some(Glyph::Envelope)),
            (Glyph::Arrow, Some(Glyph::Selection)),
            (Glyph::ZoomIn, None),
            (Glyph::ZoomOut, None),
            (Glyph::Arrow, Some(Glyph::Shuffle)),
            (Glyph::Arrow, Some(Glyph::Slip)),
            (Glyph::Arrow, Some(Glyph::Slide)),
            (Glyph::Arrow, Some(Glyph::SplitTrim)),
            (Glyph::Resize, Some(Glyph::Stretch)),
            (Glyph::Resize, Some(Glyph::Slip)),
            (Glyph::Resize, Some(Glyph::Slide)),
            (Glyph::Resize, Some(Glyph::Shuffle)),
        ];
        for (i, (b, g)) in all.into_iter().enumerate() {
            std::fs::write(format!("{dir}/cur{i:02}.rgba"), cursor_rgba(b, g, 64)).expect("write");
        }
    }

    #[test]
    fn tools_cycle_both_ways() {
        assert_eq!(Tool::Normal.cycle(1), Tool::Envelope);
        assert_eq!(Tool::Zoom.cycle(1), Tool::Normal);
        assert_eq!(Tool::Normal.cycle(-1), Tool::Zoom);
    }

    #[test]
    fn cursors_have_an_opaque_body_and_an_outline() {
        let rgba = rasterize(&[Layer { glyph: Glyph::Arrow, offset: pos2(0.0, 0.0), scale: 1.0, fill: [255; 3] }], 32);
        let px = |x: u32, y: u32| &rgba[((y * 32 + x) * 4) as usize..((y * 32 + x) * 4 + 4) as usize];
        // Inside the pointer's head: white; just left of its edge: the dark outline; far away: clear.
        assert_eq!(px(4, 8), [255, 255, 255, 255]);
        assert!(px(2, 8)[0] < 60 && px(2, 8)[3] > 100, "{:?}", px(2, 8));
        assert_eq!(px(30, 2)[3], 0);
    }
}
