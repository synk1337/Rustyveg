//! Writing a project of CapCut: it opens no edit of another program, but its own projects are folders of
//! plain JSON, that can be written like any other file.
//!
//! The format is not published: this is what its projects look like, and it changes with its versions. So what
//! names a version, and what the newest ones added, is taken from a project that the CapCut of this computer
//! wrote itself, when there is one ([`Shape`]).
//!
//! It counts in microseconds. A picture is at its scale 1 when what is left of it fits the frame; its
//! place is that of its middle, in halves of the frame, upward. The points of a setting count in the time
//! of the media. Two clips of a track never overlap: with a transition, they meet in its middle.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rveg_core::{Envelope, FrameRate, Handles, Keyframe, ParamValue, PluginRef, Time, VelocityMap, tr};
use rveg_video::font::Face;
use serde_json::{Map, Value, json};

use super::bends::bent;
use super::describe::{Described, points};
use super::laid::{Cut, apart, cuts, frame, heard, rate_of, told};
use super::names::{self, Look};
use super::{Clip, Keys, MIDDLE_DB, Pace, Passage, Source, Title, build};
use crate::document::write_atomic;
use crate::model::{BlendMode, Fade};

/// The folder of its projects, in that of what it keeps.
const PROJECTS: &str = "com.lveditor.draft";

/// A point of its texts, in widths of the picture, whatever its shape: that is the height of a line, not that of an em.
pub(super) const POINT: f64 = 0.005_81;

/// The lines of a font, in ems.
pub(super) struct Lines {
    /// What it calls a line. The space added between the lines, or between the letters, is counted in this too.
    pub(super) theirs: f64,
    /// From a line to the next one here.
    pub(super) ours: f64,
    /// How much lower a text is here than there, at the same place: both have the middle of its lines there, but not
    /// the same idea of what a line is.
    pub(super) drop: f64,
}

pub(super) fn lines_of(face: Option<&Face>) -> Lines {
    let Some(f) = face else { return Lines { theirs: 0.94, ours: 1.2, drop: 0.0 } };
    let (up, down) = f.typographic();
    let em = |v: f32| f64::from(v / f.units_per_em);
    Lines { theirs: em(up + down).max(0.1), ours: em(f.ascent + f.descent + f.line_gap).max(0.1), drop: em((f.ascent - f.descent - up + down) / 2.0) }
}

/// How long a photo can last.
const PHOTO: i64 = 10_800_000_000;

/// Where a project that is whole says what is in it, and the copies some versions keep of it.
const CONTENT: &str = "draft_content.json";
const COPIES: [&str; 2] = ["draft_info.json", "template-2.tmp"];
const ABOUT: &str = "draft_meta_info.json";

/// Since a project may hold several timelines: the folder of each, what lists them, and how they are laid out.
const TIMELINES: &str = "Timelines";
const LIST: &str = "project.json";
const LAYOUT: &str = "timeline_layout.json";
/// The folders of its list of files.
const STORE: &str = "draft_virtual_store.json";

/// The largest project looked at, in bytes.
const LARGEST: u64 = 80 << 20;

/// An empty timeline.
const EMPTY: &str = r#"{"canvas_config":{"background":null,"height":1080,"ratio":"original","width":1920},"color_space":0,
"config":{"adjust_max_index":1,"attachment_info":[],"combination_max_index":1,"export_range":null,"extract_audio_last_index":1,"lyrics_recognition_id":"","lyrics_sync":true,"lyrics_taskinfo":[],"maintrack_adsorb":true,"material_save_mode":0,"multi_language_current":"none","multi_language_list":[],"multi_language_main":"none","multi_language_mode":"none","original_sound_last_index":1,"record_audio_last_index":1,"sticker_max_index":1,"subtitle_keywords_config":null,"subtitle_recognition_id":"","subtitle_sync":true,"subtitle_taskinfo":[],"system_font_list":[],"use_float_render":false,"video_mute":false,"zoom_info_params":null},
"cover":null,"create_time":0,"duration":0,"extra_info":null,"fps":30.0,"free_render_index_mode_on":false,"group_container":null,"id":"","is_drop_frame_timecode":false,"keyframe_graph_list":[],
"keyframes":{"adjusts":[],"audios":[],"effects":[],"filters":[],"handwrites":[],"stickers":[],"texts":[],"videos":[]},
"lyrics_effects":[],"materials":{},"mutable_config":null,"name":"","new_version":"140.0.0","path":"","relationships":[],"render_index_track_mode_on":true,"retouch_cover":null,"source":"default","static_cover_image_path":"","time_marks":null,"tracks":[],"update_time":0,"version":360000,
"platform":{"app_id":359289,"app_source":"cc","app_version":"6.7.0","os":"windows"},"last_modified_platform":{"app_id":359289,"app_source":"cc","app_version":"6.7.0","os":"windows"}}"#;

/// What its timelines use, by kind.
const MATERIALS: [&str; 52] = [
    "ai_translates", "audio_balances", "audio_effects", "audio_fades", "audio_track_indexes", "audios", "beats", "canvases", "chromas", "color_curves", "common_mask", "digital_human_model_dressing", "digital_humans", "drafts", "effects", "flowers", "green_screens",
    "handwrites", "hsl", "images", "log_color_wheels", "loudnesses", "manual_beautys", "manual_deformations", "material_animations", "material_colors", "multi_language_refs", "placeholder_infos", "placeholders", "plugin_effects", "primary_color_wheels",
    "realtime_denoises", "shapes", "smart_crops", "smart_relights", "sound_channel_mappings", "speeds", "stickers", "tail_leaders", "text_templates", "texts", "time_marks", "transitions", "video_effects", "video_trackings", "videos", "vocal_beautifys",
    "vocal_separations", "ai_audio_effects", "face_effects", "motion_blurs", "video_masks",
];

/// What is said of a project in its list.
const SHEET: &str = r#"{"cloud_draft_cover":false,"cloud_draft_sync":false,"cloud_package_completed_time":"","draft_cloud_capcut_purchase_info":"","draft_cloud_last_action_download":false,"draft_cloud_package_type":"","draft_cloud_purchase_info":"","draft_cloud_template_id":"","draft_cloud_tutorial_info":"","draft_cloud_videocut_purchase_info":"","draft_cover":"","draft_deeplink_url":"",
"draft_enterprise_info":{"draft_enterprise_extra":"","draft_enterprise_id":"","draft_enterprise_name":"","enterprise_material":[]},"draft_fold_path":"","draft_id":"","draft_is_ai_packaging_used":false,"draft_is_ai_shorts":false,"draft_is_ai_translate":false,"draft_is_article_video_draft":false,"draft_is_cloud_temp_draft":false,"draft_is_from_deeplink":"false","draft_is_invisible":false,
"draft_materials":[],"draft_materials_copied_info":[],"draft_name":"","draft_need_rename_folder":false,"draft_new_version":"","draft_removable_storage_device":"","draft_root_path":"","draft_segment_extra_info":[],"draft_timeline_materials_size_":0,"draft_type":"","tm_draft_cloud_completed":"","tm_draft_cloud_modified":0,"tm_draft_create":0,"tm_draft_modified":0,"tm_draft_removed":0,"tm_duration":0}"#;

/// What a picture file is said to be, besides what changes.
const PICTURE: &str = r##"{"aigc_type":"none","audio_fade":null,"cartoon_path":"","category_id":"","category_name":"local","check_flag":63487,"crop_ratio":"free","crop_scale":1.0,"extra_type_option":0,"formula_id":"","freeze":null,"intensifies_audio_path":"","intensifies_path":"","is_ai_generate_content":false,
"is_copyright":false,"is_text_edit_overdub":false,"is_unified_beauty_mode":false,"local_id":"","material_id":"","material_url":"","matting":{"flag":0,"has_use_quick_brush":false,"has_use_quick_eraser":false,"interactiveTime":[],"path":"","strokes":[]},"media_path":"","object_locked":null,
"origin_material_id":"","picture_from":"none","picture_set_category_id":"","picture_set_category_name":"","request_id":"","reverse_intensifies_path":"","reverse_path":"","smart_motion":null,"source":0,"source_platform":0,"stable":{"matrix_path":"","stable_level":0,"time_range":{"duration":0,
"start":0}},"team_id":"","video_algorithm":{"algorithms":[],"complement_frame_config":null,"deflicker":null,"gameplay_configs":[],"motion_blur_config":null,"noise_reduction":null,"path":"","quality_enhance":null,"time_range":null}}"##;

/// The same for a sound.
const SOUND: &str = r##"{"app_id":0,"category_id":"","category_name":"local","check_flag":1,"copyright_limit_type":"none","effect_id":"","formula_id":"","intensifies_path":"","is_ai_clone_tone":false,"is_text_edit_overdub":false,"is_ugc":false,"music_id":"","query":"","request_id":"","resource_id":"","search_id":"",
"source_from":"","source_platform":0,"team_id":"","text_id":"","tone_category_id":"","tone_category_name":"","tone_effect_id":"","tone_effect_name":"","tone_second_category_id":"","tone_second_category_name":"","tone_speaker":"","tone_type":"","type":"extract_music","video_id":"","wave_points":[]}"##;

/// The same for a text.
const TEXT: &str = r##"{"add_type":0,"background_alpha":1.0,"background_color":"","background_height":0.14,"background_horizontal_offset":0.0,"background_round_radius":0.0,"background_style":0,"background_vertical_offset":0.0,"background_width":0.14,"base_content":"","bold_width":0.0,"border_alpha":1.0,"border_color":"",
"border_width":0.08,"caption_template_info":null,"check_flag":7,"combo_info":{"text_templates":[]},"fixed_height":-1.0,"fixed_width":-1.0,"font_category_id":"","font_category_name":"","font_id":"","font_name":"","font_resource_id":"","font_source_platform":0,"font_team_id":"","font_title":"none",
"font_url":"","fonts":[],"force_apply_line_max_width":false,"global_alpha":1.0,"group_id":"","has_shadow":false,"initial_scale":1.0,"inner_padding":-1.0,"is_rich_text":false,"italic_degree":0,"ktv_color":"","language":"","layer_weight":1,"letter_spacing":0.0,"line_feed":1,"line_max_width":0.82,
"line_spacing":0.02,"multi_language_current":"none","name":"","original_size":[],"preset_category":"","preset_category_id":"","preset_has_set_alignment":false,"preset_id":"","preset_index":0,"preset_name":"","recognize_task_id":"","recognize_type":0,"relevance_segment":[],"shadow_alpha":0.9,
"shadow_angle":-45.0,"shadow_color":"","shadow_distance":5.0,"shadow_point":{"x":0.6,"y":-0.6},"shadow_smoothing":0.45,"shape_clip_x":false,"shape_clip_y":false,"source_from":"","style_name":"","sub_type":0,"subtitle_keywords":null,"subtitle_template_original_fontsize":0.0,"text_alpha":1.0,
"text_curve":null,"text_preset_resource_id":"","text_size":30,"text_to_audio_ids":[],"tts_auto_update":false,"type":"text","typesetting":0,"underline":false,"underline_offset":0.22,"underline_width":0.05,"use_effect_default_color":true,"words":{"end_time":[],"start_time":[],"text":[]}}"##;

/// The same for a clip of any kind.
const CLIP: &str = r##"{"caption_info":null,"cartoon":false,"clip":null,"color_correct_alg_result":"","common_keyframes":[],"desc":"","digital_human_template_group_id":"","enable_adjust":false,"enable_adjust_mask":false,"enable_color_correct_adjust":false,"enable_color_curves":true,"enable_color_match_adjust":false,
"enable_color_wheels":true,"enable_hsl":false,"enable_lut":false,"enable_smart_color_adjust":false,"enable_video_mask":true,"group_id":"","hdr_settings":null,"intensifies_audio":false,"is_loop":false,"is_placeholder":false,"is_tone_modify":false,"keyframe_refs":[],"last_nonzero_volume":1.0,
"lyric_keyframes":null,"raw_segment_id":"","render_timerange":{"duration":0,"start":0},"responsive_layout":{"enable":false,"horizontal_pos_layout":0,"size_layout":0,"target_follow":"","vertical_pos_layout":0},"reverse":false,"speed":1.0,"state":0,"template_id":"","template_scene":"default",
"track_attribute":0,"track_render_index":0,"uniform_scale":null,"visible":true,"volume":1.0}"##;

/// What is said of a file in the list of the project.
const LISTED: &str = r##"{"ai_group_type":"","enter_from":0,"item_source":1,"md5":"","sub_time_range":{"duration":-1,"start":-1},"type":0}"##;

/// The blend modes it has: their name there, and the numbers it knows them by.
pub(super) fn blend(mode: BlendMode) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match mode {
        BlendMode::Multiply => ("Multiply", "6758325895519277582", "871333"),
        BlendMode::ColorDodge => ("Color Dodge", "6758325800031752712", "871334"),
        BlendMode::ColorBurn => ("Color Burn", "6758325724848853518", "871335"),
        BlendMode::LinearBurn => ("Linear Burn", "6758325619253056013", "871336"),
        BlendMode::SoftLight => ("Soft Light", "6758325439212556814", "871337"),
        BlendMode::HardLight => ("Hard Light", "6758325264670790152", "871338"),
        BlendMode::Screen => ("Screen", "6758325170760323597", "871339"),
        BlendMode::Overlay => ("Overlay", "6758324989931295240", "871340"),
        BlendMode::Lighten => ("Lighten", "6758324919789949453", "871341"),
        BlendMode::Darken => ("Darken", "6758324839670354445", "871342"),
        _ => return None,
    })
}

/// The blend mode it knows by this number.
pub(super) fn blend_of(number: &str) -> Option<BlendMode> {
    BlendMode::all().find(|m| blend(*m).is_some_and(|b| b.1 == number))
}

/// The transition it knows by this number.
pub(super) fn look_of(number: &str) -> Option<Look> {
    let color = |name: &str| names::transition(name, None);
    Some(match number {
        "6724845717472416269" | "6724846004274729480" => Look::Dissolve,
        "6724845376098013708" => color("Dip to white"),
        "6724239388189921806" => color("Dip to black"),
        "6724849898857959950" => color("Wipe right"),
        "6724849999336706573" => color("Wipe left"),
        "6724227717195108867" => color("Slide left"),
        _ => return None,
    })
}

/// The transition of it that looks like `look`, a plain crossfade without: its name there, and its number.
pub(super) fn transition(look: Option<&PluginRef>) -> Option<(&'static str, &'static str)> {
    let Some(look) = look else { return Some(MIX) };
    match look.plugin.as_str() {
        "rveg.crossfade" => Some(MIX),
        "rveg.dip_to_color" => match look.params.get("color") {
            Some(ParamValue::Color([r, g, b, _])) if r.min(*g).min(*b) > 0.9 => Some(("White Flash", "6724845376098013708")),
            Some(ParamValue::Color([r, g, b, _])) if r.max(*g).max(*b) > 0.1 => None,
            _ => Some(("Black Fade", "6724239388189921806")),
        },
        "rveg.linear_wipe" => match super::names::wipe_code(look)? {
            1 => Some(("Wipe Right", "6724849898857959950")),
            _ => None,
        },
        _ => None,
    }
}

const MIX: (&str, &str) = ("Mix", "6724845717472416269");

/// The folders where the CapCut of this computer keeps its projects, the most likely first.
pub fn homes() -> Vec<PathBuf> {
    let own = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let kept = if cfg!(windows) { own("LOCALAPPDATA").map(|d| d.join("CapCut").join("User Data")) } else { own("HOME").map(|d| d.join("Movies").join("CapCut").join("User Data")) };
    let Some(kept) = kept.filter(|k| k.is_dir()) else { return Vec::new() };
    // One can choose another place, that it writes here.
    let settings = std::fs::read(kept.join("Config").join("globalSetting")).unwrap_or_default();
    let chosen = super::xml::decode(&settings).lines().find_map(|l| l.trim().strip_prefix("currentCustomDraftPath=").map(|p| PathBuf::from(p.trim().trim_matches('"').replace("\\\\", "\\"))));
    let all = [chosen, Some(kept.join("Projects").join(PROJECTS))];
    all.into_iter().flatten().filter(|p| p.is_dir()).collect()
}

/// `kept`: read as it is written here, or by it.
fn object(text: &str) -> Map<String, Value> {
    serde_json::from_str(text).unwrap_or_default()
}

fn object_of(v: Value) -> Map<String, Value> {
    if let Value::Object(o) = v { o } else { Map::new() }
}

/// `kept` with `values` in it.
fn filled(kept: &Map<String, Value>, values: Value) -> Value {
    let mut out = kept.clone();
    if let Value::Object(values) = values {
        out.extend(values);
    }
    Value::Object(out)
}

/// What the projects of one version look like.
struct Shape {
    content: Map<String, Value>,
    about: Map<String, Value>,
    /// The copies it keeps of a timeline.
    copies: Vec<&'static str>,
    /// What it says of a picture, a sound, a text, a clip and a track.
    picture: Map<String, Value>,
    sound: Map<String, Value>,
    text: Map<String, Value>,
    clip: Map<String, Value>,
    track: Map<String, Value>,
    /// What lists its timelines, and what lays them out, when each has a folder.
    timelines: Option<(Map<String, Value>, Map<String, Value>)>,
    /// Whether the folders of its list of files are apart.
    store: bool,
}

impl Shape {
    fn usual() -> Shape {
        let (mut content, about) = (object(EMPTY), object(SHEET));
        content.insert("materials".into(), Value::Object(MATERIALS.iter().map(|m| ((*m).to_owned(), json!([]))).collect()));
        if cfg!(target_os = "macos") {
            for name in ["platform", "last_modified_platform"] {
                content[name]["os"] = json!("mac");
            }
        }
        let track = object(r#"{"attribute":0,"flag":0}"#);
        Shape { content, about, copies: COPIES[..1].to_vec(), picture: object(PICTURE), sound: object(SOUND), text: object(TEXT), clip: object(CLIP), track, timelines: None, store: false }
    }

    /// That of the last project in the folder `root` that can be read, or the usual one.
    fn of(root: &Path) -> Shape {
        let mut shape = Shape::usual();
        let changed = |p: &PathBuf| std::fs::metadata(p.join(CONTENT)).and_then(|m| m.modified()).ok();
        let mut all: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(root).into_iter().flatten().flatten().map(|e| e.path()).filter_map(|p| Some((changed(&p)?, p))).collect();
        all.sort_by_key(|a| std::cmp::Reverse(a.0));
        // Some of its versions scramble what they write: it is of no use here.
        let small = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.len() < LARGEST);
        let read = |p: PathBuf| std::fs::read(&p).ok().filter(|_| small(&p)).and_then(|b| serde_json::from_slice::<Map<String, Value>>(&b).ok());
        let last = all.into_iter().take(12).map(|a| a.1).find_map(|p| Some((read(p.join(CONTENT)).filter(|c| c.get("tracks").is_some_and(Value::is_array) && !ours(c))?, p)));
        let Some((content, folder)) = last else { return shape };
        for (name, value) in &content {
            match (name.as_str(), shape.content.get_mut(name)) {
                ("platform" | "last_modified_platform" | "version" | "new_version" | "render_index_track_mode_on" | "source", Some(own)) => own.clone_from(value),
                ("materials" | "config" | "keyframes", Some(Value::Object(own))) => {
                    for (name, value) in value.as_object().into_iter().flatten().filter(|v| !own.contains_key(v.0)).collect::<Vec<_>>() {
                        own.insert(name.clone(), emptied(value));
                    }
                }
                (_, Some(_)) => {}
                (_, None) => drop(shape.content.insert(name.clone(), emptied(value))),
            }
        }
        for (name, value) in read(folder.join(ABOUT)).into_iter().flatten() {
            if name == "draft_new_version" || !shape.about.contains_key(&name) {
                let value = if name == "draft_new_version" { value } else { emptied(&value) };
                shape.about.insert(name, value);
            }
        }
        // Each kind of thing, as the first one of it is written.
        let materials = |kind: &str| content.get("materials").and_then(|m| m.get(kind)?.get(0));
        let tracks = content.get("tracks").and_then(Value::as_array);
        let clip = |kind: &str| tracks.into_iter().flatten().filter(|t| t["type"] == kind).find_map(|t| t["segments"].get(0));
        for (own, seen) in [
            (&mut shape.picture, materials("videos")),
            (&mut shape.sound, materials("audios")),
            (&mut shape.text, materials("texts")),
            (&mut shape.clip, clip("video").or_else(|| clip("audio"))),
            (&mut shape.track, tracks.and_then(|t| t.first())),
        ] {
            for (name, value) in seen.and_then(Value::as_object).into_iter().flatten() {
                if name == "check_flag" {
                    own.insert(name.clone(), value.clone());
                } else if !own.contains_key(name) {
                    own.insert(name.clone(), emptied(value));
                }
            }
        }
        shape.copies = COPIES.into_iter().filter(|c| folder.join(c).is_file()).collect();
        shape.timelines = read(folder.join(TIMELINES).join(LIST)).filter(|l| l.get("timelines").is_some_and(Value::is_array)).map(|l| (l, read(folder.join(LAYOUT)).unwrap_or_default()));
        shape.store = folder.join(STORE).is_file();
        shape
    }
}

/// Whether a project comes from here: it says nothing more than what is known already.
fn ours(content: &Map<String, Value>) -> bool {
    content.get("extra_info").is_some_and(|v| v == MARK)
}

/// What tells our own projects, until CapCut writes them again.
const MARK: &str = "rustyveg";

/// `v` without what it says: its shape only, and the plain words and the negative numbers that say « none ».
fn emptied(v: &Value) -> Value {
    match v {
        Value::Null => Value::Null,
        Value::Bool(_) => json!(false),
        Value::Number(n) if n.as_f64().is_some_and(|n| n < 0.0) => v.clone(),
        Value::Number(n) if n.is_f64() => json!(0.0),
        Value::Number(_) => json!(0),
        Value::String(s) if s.len() < 24 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') => v.clone(),
        Value::String(_) => json!(""),
        Value::Array(_) => json!([]),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), emptied(v))).collect()),
    }
}

/// Identifiers as it makes them, the same ones for the same project at the same instant.
struct Ids {
    seed: u64,
    made: u64,
}

impl Ids {
    fn next(&mut self) -> String {
        self.made += 1;
        let half = |side: u8| {
            let mut h = DefaultHasher::new();
            (self.seed, self.made, side).hash(&mut h);
            h.finish()
        };
        let (a, b) = (half(0), half(1));
        format!("{:08X}-{:04X}-4{:03X}-{:04X}-{:012X}", a >> 32, a >> 16 & 0xffff, a & 0xfff, b >> 48 & 0x3fff | 0x8000, b & 0xffff_ffff_ffff)
    }
}

/// Microseconds.
fn us(t: f64) -> i64 {
    (t * 1e6).round() as i64
}

/// In the picture that starts there, never the one before.
fn us_after(t: f64) -> i64 {
    (t * 1e6 - 0.01).ceil().max(0.0) as i64
}

pub(super) fn slashes(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix(r"\\?\").unwrap_or(&text).replace('\\', "/")
}

struct Writer<'a> {
    d: &'a Described,
    shape: &'a Shape,
    rate: FrameRate,
    size: (f64, f64),
    ids: Ids,
    materials: Map<String, Value>,
    /// Those of the files: by file, and whether it is for its sound.
    known: HashMap<(usize, bool), String>,
    /// What is said of each file in the list of the project.
    listed: Vec<Value>,
    /// Of its files, in bytes.
    weight: u64,
    now: i64,
}

/// The project `name` for the edit `d`, in the folder `folder`, that is made. `now`: when.
pub(super) fn write(d: &Described, name: &str, folder: &Path, now: SystemTime) -> Result<(), String> {
    let failed = |path: &Path, e: std::io::Error| tr!("{path}: {error}", path = path.display(), error = e);
    let root = folder.parent().unwrap_or(folder);
    let shape = Shape::of(root);
    let s = &d.edit.sequences[d.edit.main];
    let (w, h) = s.size.unwrap_or((1920, 1080));
    let rate = rate_of(told(s.rate.unwrap_or(FrameRate::FPS_30)));
    let now = now.duration_since(UNIX_EPOCH).map_or(0, |t| t.as_micros() as i64);
    let mut seed = DefaultHasher::new();
    (name, now).hash(&mut seed);
    let mut writer = Writer {
        d,
        shape: &shape,
        rate,
        size: (f64::from(w), f64::from(h)),
        ids: Ids { seed: seed.finish(), made: 0 },
        materials: shape.content["materials"].as_object().cloned().unwrap_or_default(),
        known: HashMap::new(),
        listed: Vec::new(),
        weight: 0,
        now,
    };
    std::fs::create_dir_all(folder).map_err(|e| failed(folder, e))?;
    let filler = folder.join("Resources").join("black.png");
    let tracks = writer.tracks(&filler);
    if tracks.filled {
        std::fs::create_dir_all(folder.join("Resources")).map_err(|e| failed(folder, e))?;
        std::fs::write(&filler, rveg_video::png::encode_rgb8(w, h, &vec![0; 3 * w as usize * h as usize])).map_err(|e| failed(&filler, e))?;
    }
    let (mut content, mut about) = (shape.content.clone(), shape.about.clone());
    content.insert("materials".into(), Value::Object(std::mem::take(&mut writer.materials)));
    let id = writer.ids.next();
    for (key, value) in [
        ("id", json!(id)),
        ("extra_info", json!(MARK)),
        ("duration", json!(tracks.end)),
        ("fps", json!(rate.fps())),
        ("canvas_config", json!({ "width": w, "height": h, "ratio": "original", "background": null })),
        ("tracks", Value::Array(tracks.tracks)),
    ] {
        content.insert(key.into(), value);
    }
    // Nothing goes to the left when a clip is taken away, where there were holes already.
    content["config"]["maintrack_adsorb"] = json!(!tracks.filled);
    let device = slashes(root).split_once('/').map(|d| d.0.to_owned()).filter(|d| d.ends_with(':')).unwrap_or_default();
    let groups = [0, 1, 2, 3, 6, 7, 8].map(|t| json!({ "type": t, "value": if t == 0 { writer.listed.clone() } else { Vec::new() } }));
    for (key, value) in [
        ("draft_id", json!(writer.ids.next())),
        ("draft_name", json!(name)),
        ("draft_fold_path", json!(slashes(folder))),
        ("draft_root_path", json!(slashes(root))),
        ("draft_removable_storage_device", json!(device)),
        ("draft_materials", json!(groups)),
        ("draft_is_from_deeplink", json!("false")),
        ("tm_draft_create", json!(now)),
        ("tm_draft_modified", json!(now)),
        ("tm_duration", json!(tracks.end)),
        ("draft_timeline_materials_size_", json!(writer.weight)),
    ] {
        about.insert(key.into(), value);
    }
    let text = Value::Object(content).to_string();
    let save = |name: &Path, text: &str| write_atomic(&folder.join(name), text.as_bytes(), false).map_err(|e| failed(&folder.join(name), e));
    let timeline = |place: &Path| {
        shape.copies.iter().try_for_each(|copy| save(&place.join(copy), &text))?;
        save(&place.join(CONTENT), &text)
    };
    if let Some((list, layout)) = &shape.timelines {
        let own = Path::new(TIMELINES).join(&id);
        std::fs::create_dir_all(folder.join(&own)).map_err(|e| failed(&folder.join(&own), e))?;
        timeline(&own)?;
        let one = &d.edit.sequences[d.edit.main].name;
        let one = if one.is_empty() { name } else { one };
        let mut list = list.clone();
        list.extend(object_of(json!({ "id": writer.ids.next(), "main_timeline_id": id, "create_time": now, "update_time": now, "timelines": [{ "id": id, "name": one, "create_time": now, "update_time": now, "is_marked_delete": false }] })));
        save(&Path::new(TIMELINES).join(LIST), &Value::Object(list).to_string())?;
        let mut layout = layout.clone();
        layout.extend(object_of(json!({ "dockItems": [{ "dockIndex": 0, "ratio": 1, "timelineIds": [id], "timelineNames": [one] }], "layoutOrientation": 1 })));
        save(Path::new(LAYOUT), &Value::Object(layout).to_string())?;
    }
    if shape.store {
        let files: Vec<Value> = writer.listed.iter().map(|l| json!({ "child_id": l["id"], "parent_id": "" })).collect();
        let top = json!({ "creation_time": 0, "display_name": "", "filter_type": 0, "id": "", "import_time": 0, "import_time_us": 0, "material_color_tag": "", "sort_sub_type": 0, "sort_type": 0, "subdraft_filter_type": 0 });
        let groups = json!([{ "type": 0, "value": [top] }, { "type": 1, "value": files }, { "type": 2, "value": [] }]);
        save(Path::new(STORE), &json!({ "draft_materials": [], "draft_virtual_store": groups }).to_string())?;
    }
    timeline(Path::new(""))?;
    // It shows the project once this is there.
    save(Path::new(ABOUT), &Value::Object(about).to_string())?;
    told_of(root);
    Ok(())
}

/// Has CapCut look at its projects again, if it is open: it only does when something is added among them or taken
/// away, and what was rendered came long after the folder of this one was made.
fn told_of(root: &Path) {
    /// It does not see what is gone at once (it does what stays for 50 ms).
    const SEEN: Duration = Duration::from_millis(300);
    let sign = root.join(".rustyveg");
    if std::fs::create_dir(&sign).is_ok() {
        std::thread::sleep(SEEN);
        let _ = std::fs::remove_dir(&sign);
    }
}

struct Tracks {
    tracks: Vec<Value>,
    end: i64,
    /// A black picture is where the lowest track had nothing.
    filled: bool,
}

impl<'a> Writer<'a> {
    fn tracks(&mut self, filler: &Path) -> Tracks {
        let s = &self.d.edit.sequences[self.d.edit.main];
        let heard = heard(s, |c| c.gain.len() < 2);
        let with: std::collections::HashSet<*const Clip> = heard.values().map(|c| std::ptr::from_ref(*c)).collect();
        let end = s.video.iter().chain(&s.audio).filter(|t| !t.muted).flat_map(|t| &t.clips).map(|c| us(self.rate.time_of_frame(frame(self.rate, c.end())).seconds())).max().unwrap_or(0);
        let mut out = Tracks { tracks: Vec::new(), end, filled: false };
        for t in s.video.iter().rev().filter(|t| !t.muted) {
            let words = t.clips.iter().all(|c| matches!(c.source, Source::Titles(_)));
            let cuts = cuts(t, self.rate);
            // The lowest track of pictures has no holes: it may bring its clips together.
            let main = !words && !out.tracks.iter().any(|t| t["type"] == "video");
            let at = out.tracks.len();
            let mut segments = Vec::new();
            let mut last = 0;
            for (i, cut) in cuts.iter().enumerate() {
                let next = cuts.get(i + 1).and_then(|n| n.into.as_ref());
                let start = us(self.rate.time_of_frame(cut.start).seconds());
                if main && start > last {
                    segments.push(self.black(filler, (last, start), at));
                    out.filled = true;
                }
                last = us(self.rate.time_of_frame(cut.end).seconds());
                segments.extend(match &cut.clip.source {
                    Source::Titles(titles) => titles.first().map(|t| self.words(cut, t, at)),
                    Source::File(i) => Some(self.picture(cut, *i, next, heard.get(&std::ptr::from_ref(cut.clip)).copied(), at)),
                    _ => None,
                });
            }
            if !segments.is_empty() {
                let track = self.track(if words { "text" } else { "video" }, &t.name, segments);
                out.tracks.push(track);
            }
        }
        for t in s.audio.iter().filter(|t| !t.muted) {
            for layer in apart(t, self.rate) {
                let at = out.tracks.len();
                let segments: Vec<Value> = layer.iter().filter(|c| !with.contains(&std::ptr::from_ref(c.clip))).filter_map(|c| self.sound(c, at)).collect();
                if !segments.is_empty() {
                    let track = self.track("audio", &t.name, segments);
                    out.tracks.push(track);
                }
            }
        }
        out
    }

    fn track(&mut self, kind: &str, name: &str, segments: Vec<Value>) -> Value {
        filled(&self.shape.track, json!({ "id": self.ids.next(), "is_default_name": name.is_empty(), "name": name, "segments": segments, "type": kind }))
    }

    /// Adds `value` to the materials of `kind`, and gives its identifier.
    fn material(&mut self, kind: &str, mut value: Value) -> String {
        let id = self.ids.next();
        value["id"] = json!(id);
        if let Some(all) = self.materials.entry(kind).or_insert_with(|| json!([])).as_array_mut() {
            all.push(value);
        }
        id
    }

    /// The material of file `i`, for its picture or for its sound.
    fn file(&mut self, i: usize, sound: bool) -> String {
        if let Some(id) = self.known.get(&(i, sound)) {
            return id.clone();
        }
        let (m, f) = (&self.d.edit.media[i], self.d.facts[i].clone().unwrap_or_default());
        let size = m.size.unwrap_or((self.size.0 as u32, self.size.1 as u32));
        let length = if f.still { PHOTO } else { m.length.map_or(0, |l| us(l.seconds())) };
        let id = self.source(&m.path, &m.name, size, length, f.still, sound, !f.sounds.is_empty());
        self.known.insert((i, sound), id.clone());
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn source(&mut self, path: &Path, name: &str, size: (u32, u32), length: i64, still: bool, sound: bool, has_sound: bool) -> String {
        let local = self.ids.next().to_lowercase();
        let name = if name.is_empty() { path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { name.to_owned() };
        let kind = if sound { "music" } else if still { "photo" } else { "video" };
        let seconds = self.now / 1_000_000;
        self.weight += std::fs::metadata(path).map_or(0, |m| m.len());
        self.listed.push(filled(&object(LISTED), json!({ "create_time": seconds, "duration": if still { 5_000_000 } else { length }, "extra_info": name, "file_Path": slashes(path), "height": if sound { 0 } else { size.1 }, "id": local, "import_time": seconds, "import_time_ms": self.now, "metetype": kind, "roughcut_time_range": { "duration": if sound || still { -1 } else { length }, "start": if sound || still { -1 } else { 0 } }, "width": if sound { 0 } else { size.0 } })));
        if sound {
            let id = self.material(
                "audios",
                filled(&self.shape.sound, json!({ "duration": length, "local_material_id": local, "name": name, "path": slashes(path) })),
            );
            if let Some(m) = self.materials.get_mut("audios").and_then(Value::as_array_mut).and_then(|a| a.last_mut()) {
                m["music_id"] = json!(id);
            }
            return id;
        }
        self.material(
            "videos",
            filled(&self.shape.picture, json!({ "crop": whole_crop([0.0; 4]), "duration": length, "has_audio": has_sound, "height": size.1, "local_material_id": local, "material_name": name, "path": slashes(path), "type": if still { "photo" } else { "video" }, "width": size.0 })),
        )
    }

    /// What each clip of a sound, or of a picture, refers to besides its media: its speed first.
    fn beside(&mut self, way: &Way, picture: bool, between: Option<String>) -> Vec<String> {
        let curve = match &way.curve {
            None => Value::Null,
            Some(points) => json!({ "id": self.ids.next(), "name": "Custom", "speed_points": points.iter().map(|(x, y)| json!({ "x": x, "y": y })).collect::<Vec<_>>() }),
        };
        let mut out = vec![self.material("speeds", json!({ "curve_speed": curve, "mode": i32::from(way.curve.is_some()), "speed": way.speed, "type": "speed" }))];
        out.push(self.material("placeholder_infos", json!({ "error_path": "", "error_text": "", "meta_type": "none", "res_path": "", "res_text": "", "type": "placeholder_info" })));
        out.extend(between);
        if picture {
            out.push(self.material("canvases", json!({ "album_image": "", "blur": 0.0, "color": "", "image": "", "image_id": "", "image_name": "", "source_platform": 0, "team_id": "", "type": "canvas_color" })));
        }
        out.push(self.material("sound_channel_mappings", json!({ "audio_channel_mapping": 0, "is_config_open": false, "type": "none" })));
        out.push(self.material("vocal_separations", json!({ "choice": 0, "production_path": "", "removed_sounds": [], "time_range": null, "type": "vocal_separation" })));
        out
    }

    /// A clip of any kind.
    fn segment(&mut self, material: &str, refs: Vec<String>, target: (i64, i64), source: Option<(i64, i64)>, at: usize) -> Value {
        filled(&self.shape.clip, json!({ "extra_material_refs": refs, "id": self.ids.next(), "material_id": material, "render_index": at, "source_timerange": source.map(|(start, duration)| json!({ "duration": duration, "start": start })), "target_timerange": { "duration": target.1 - target.0, "start": target.0 } }))
    }

    /// Nothing, from one instant to another.
    fn black(&mut self, path: &Path, target: (i64, i64), at: usize) -> Value {
        // One for them all.
        let key = (usize::MAX, false);
        let material = match self.known.get(&key) {
            Some(id) => id.clone(),
            None => {
                let id = self.source(path, "", (self.size.0 as u32, self.size.1 as u32), PHOTO, true, false, false);
                self.known.insert(key, id.clone());
                id
            }
        };
        let refs = self.beside(&Way::plain(), true, None);
        let mut s = self.segment(&material, refs, target, Some((0, target.1 - target.0)), at);
        placed(&mut s, (1.0, 1.0), (0.0, 0.0), 0.0, 1.0, (false, false));
        s
    }

    fn picture(&mut self, cut: &Cut<'a>, i: usize, next: Option<&(&'a Passage, i64)>, sound: Option<&Clip>, at: usize) -> Value {
        let c = cut.clip;
        let still = self.d.facts[i].as_ref().is_some_and(|f| f.still);
        let length = self.d.edit.media[i].length.filter(|_| !still);
        let (way, target) = self.way(cut, length, still);
        let material = self.cropped(i, &c.crop);
        let between = next.and_then(|(p, n)| {
            let (name, number) = transition(p.look.as_ref()).unwrap_or(MIX);
            let length = us(self.rate.time_of_frame(*n).seconds());
            (*n > 0).then(|| self.material("transitions", json!({ "category_id": "", "category_name": "", "duration": length, "effect_id": number, "is_overlap": true, "name": name, "path": "", "platform": "all", "request_id": "", "resource_id": number, "type": "transition" })))
        });
        let mut refs = self.beside(&way, true, between);
        if let Some((name, number, short)) = blend(c.blend) {
            refs.push(self.material(
                "effects",
                json!({ "adjust_params": [], "algorithm_artifact_path": "", "apply_target_type": 0, "bloom_params": null, "category_id": "", "category_name": "", "color_match_info": { "source_feature_path": "", "target_feature_path": "", "target_image_path": "" }, "effect_id": short, "formula_id": "", "name": name, "panel_id": "", "path": "",
                    "platform": "all", "request_id": "", "resource_id": number, "source_platform": 0, "sub_type": "none", "time_range": null, "type": "mix_mode", "value": 1.0, "version": "" }),
            ));
        }
        let mut volume = 0.0;
        if let Some(sound) = sound {
            volume = f64::from(sound.gain.first().map_or(1.0, |g| g.1)) * self.middle(i);
            refs.extend(self.fades(cut, sound));
        }
        let mut s = self.segment(&material, refs, target, Some(way.source), at);
        (s["speed"], s["volume"], s["visible"]) = (json!(way.speed), json!(volume), json!(!c.off));
        for name in ["enable_adjust", "enable_lut"] {
            s[name] = json!(true);
        }
        s["hdr_settings"] = json!({ "intensity": 1.0, "mode": 1, "nits": 1000 });
        let flip = c.fx.iter().find(|r| r.plugin == "rveg.flip_picture").map_or((false, false), |r| {
            let on = |name: &str| matches!(r.params.get(name), Some(ParamValue::Toggle(true)));
            (on("horizontal"), on("vertical"))
        });
        // Its place once cut: that of what is left of it.
        let size = self.d.edit.media[i].size.map_or(self.size, |s| (f64::from(s.0), f64::from(s.1)));
        let crop: [f64; 4] = std::array::from_fn(|side| f64::from(c.crop[side].first().map_or(0.0, |k| k.1)).clamp(0.0, 99.0) / 100.0);
        let left = (size.0 * (1.0 - crop[0] - crop[2]).max(0.01), size.1 * (1.0 - crop[1] - crop[3]).max(0.01));
        let shift = (size.0 * (crop[0] - crop[2]) / 2.0, size.1 * (crop[1] - crop[3]) / 2.0);
        // Seen from the other side, so is what is left of it.
        let shift = (if flip.0 { -shift.0 } else { shift.0 }, if flip.1 { -shift.1 } else { shift.1 });
        let whole = (self.size.0 / left.0).min(self.size.1 / left.1);
        let frame = self.size;
        let native = c.framing.basis == super::Basis::Native && !c.framing.is_plain();
        let at = |t: Time| {
            let (scale, place, turn) = held(c, t);
            if !native {
                return [1.0, 1.0, 0.0, 0.0, 0.0];
            }
            let (sin, cos) = turn.to_radians().sin_cos();
            let (x, y) = (shift.0 * scale.0, shift.1 * scale.1);
            let middle = (place.0 * size.0 + x * cos - y * sin, place.1 * size.1 + x * sin + y * cos);
            [scale.0 / whole, scale.1 / whole, middle.0 / (frame.0 / 2.0), -middle.1 / (frame.1 / 2.0), turn]
        };
        self.moving(&mut s, cut, &way, flip, at);
        s
    }

    /// The media of file `i`, or one with this part of its picture.
    fn cropped(&mut self, i: usize, crop: &[Keys<f32>; 4]) -> String {
        let id = self.file(i, false);
        let part: [f64; 4] = std::array::from_fn(|side| f64::from(crop[side].first().map_or(0.0, |k| k.1)).clamp(0.0, 99.0) / 100.0);
        if part.iter().all(|p| *p == 0.0) {
            return id;
        }
        let own = self.materials["videos"].as_array().and_then(|all| all.iter().find(|m| m["id"] == id)).cloned();
        let Some(mut own) = own else { return id };
        own["crop"] = whole_crop(part);
        self.material("videos", own)
    }

    /// The place, the size, the turn and the opacity of a picture or of a text, with their points.
    fn moving(&mut self, s: &mut Value, cut: &Cut, way: &Way, flip: (bool, bool), at: impl Fn(Time) -> [f64; 5]) {
        let c = cut.clip;
        let begin = self.rate.time_of_frame(cut.start) - c.start;
        let times: Vec<Time> = (0..cut.end - cut.start).map(|k| begin + self.rate.time_of_frame(k)).collect();
        let f = &c.framing;
        let moves = f.scale.len() > 1 || f.place.len() > 1 || f.turn.len() > 1;
        // Through a speed that changes, the time of its points does not go as ours: straight lines, close enough.
        let along = |moves: bool| if moves { &times[..] } else { &times[..1] };
        let gone = |a: [f64; 5], b: [f64; 5]| ((a[0] - b[0]).abs() + (a[1] - b[1]).abs()) * 700.0 + (a[2] - b[2]).hypot(a[3] - b[3]) * 1400.0 + (a[4] - b[4]).abs() * 12.0;
        let keys = if way.curve.is_none() { bent(along(moves), &c.stops.place, &at, gone) } else { points(along(moves), &at, gone).into_iter().map(|(t, v)| (t, v, None)).collect() };
        let first = keys[0].1;
        let fade = |t: Time| opacity(cut, t);
        let fades = c.opacity.len() > 1 || cut.fade_in.is_some() || cut.fade_out.is_some();
        // Where a fade ends, it is a corner too.
        let ends = [cut.fade_in.map(|p| p.length), cut.fade_out.map(|p| c.length - p.length)].into_iter().flatten();
        let stops: Vec<Time> = c.stops.level.iter().copied().chain(ends).collect();
        let near = |a: [f64; 1], b: [f64; 1]| (a[0] - b[0]).abs() / 0.01;
        let seen = if way.curve.is_none() { bent(along(fades), &stops, |t| [fade(t)], near) } else { points(along(fades), |t| [fade(t)], near).into_iter().map(|(t, v)| (t, v, None)).collect() };
        placed(s, (first[0], first[1]), (first[2], first[3]), first[4], seen[0].1[0], flip);
        let still = |n: usize| keys.iter().all(|k| (k.1[n] - first[n]).abs() < 1e-6);
        // What grows says how wide and how high it is: with one of them alone, or one size for both, it is stretched.
        let grows = !still(0) || !still(1);
        if grows {
            s["uniform_scale"] = json!({ "on": false, "value": 1.0 });
        }
        let mut all = Vec::new();
        if keys.len() > 1 {
            for (n, name) in ["KFTypeScaleX", "KFTypeScaleY", "KFTypePositionX", "KFTypePositionY", "KFTypeRotation"].into_iter().enumerate() {
                if !still(n) || (n < 2 && grows) {
                    all.push(self.keys(name, keys.iter().map(|k| (way.when(k.0 - begin), k.1[n], k.2.map(|h| h[n])))));
                }
            }
        }
        if seen.len() > 1 {
            all.push(self.keys("KFTypeAlpha", seen.iter().map(|k| (way.when(k.0 - begin), k.1[0], k.2.map(|h| h[0])))));
        }
        s["common_keyframes"] = Value::Array(all);
    }

    /// The points of a setting: when, its value, and the handles of what goes to the next. There, a handle is how long
    /// after its point (before it: below 0), and how much above it.
    fn keys(&mut self, name: &str, keys: impl Iterator<Item = (i64, f64, Option<Handles>)>) -> Value {
        let keys: Vec<_> = keys.collect();
        let flat = json!({ "x": 0.0, "y": 0.0 });
        let list: Vec<Value> = keys
            .iter()
            .enumerate()
            .map(|(i, (at, v, own))| {
                let before = i.checked_sub(1).and_then(|b| Some((keys[b].2?.arrive(), at - keys[b].0)));
                let after = keys.get(i + 1).and_then(|next| Some((own.as_ref()?.leave(), next.0 - at)));
                let left = before.map_or(flat.clone(), |([x, y], long)| json!({ "x": (x - 1.0) * long as f64, "y": y }));
                let right = after.map_or(flat.clone(), |([x, y], long)| json!({ "x": x * long as f64, "y": y }));
                let curve = if before.is_some() || after.is_some() { "FreeCurveInOut" } else { "Line" };
                json!({ "curveType": curve, "graphID": "", "id": self.ids.next(), "left_control": left, "right_control": right, "string_value": "", "time_offset": at, "values": [v] })
            })
            .collect();
        json!({ "id": self.ids.next(), "keyframe_list": list, "material_id": "", "property_type": name })
    }

    /// What the sound of file `i` is turned up by: CapCut lowers those in mono, which it puts on both sides.
    fn middle(&self, i: usize) -> f64 {
        let mono = self.d.facts[i].as_ref().is_some_and(|f| f.sounds.first() == Some(&1));
        if mono { f64::from(rveg_audio::db_to_gain(MIDDLE_DB)) } else { 1.0 }
    }

    /// The fades of a sound.
    fn fades(&mut self, cut: &Cut, c: &Clip) -> Option<String> {
        let length = |p: &Option<Passage>| p.as_ref().map_or(0, |p| us(p.length.seconds()));
        let whole = us(self.rate.time_of_frame(cut.end - cut.start).seconds());
        let (fade_in, fade_out) = (length(&c.fade_in).min(whole), length(&c.fade_out));
        let fade_out = fade_out.min(whole - fade_in);
        (fade_in > 0 || fade_out > 0).then(|| self.material("audio_fades", json!({ "fade_in_duration": fade_in, "fade_out_duration": fade_out, "fade_type": 0, "type": "audio_fade" })))
    }

    fn sound(&mut self, cut: &Cut, at: usize) -> Option<Value> {
        let c = cut.clip;
        let Source::File(i) = c.source else { return None };
        let (way, target) = self.way(cut, self.d.edit.media[i].length, false);
        let (material, up) = (self.file(i, true), self.middle(i));
        let mut refs = self.beside(&way, false, None);
        let whole = target.1 - target.0;
        let long = |p: &Option<&Passage>| p.map_or(0, |p| us(p.length.seconds()));
        let fade_in = long(&cut.fade_in).min(whole);
        let fade_out = long(&cut.fade_out).min(whole - fade_in);
        if fade_in > 0 || fade_out > 0 {
            refs.push(self.material("audio_fades", json!({ "fade_in_duration": fade_in, "fade_out_duration": fade_out, "fade_type": 0, "type": "audio_fade" })));
        }
        let mut s = self.segment(&material, refs, target, Some(way.source), at);
        let begin = self.rate.time_of_frame(cut.start) - c.start;
        (s["speed"], s["visible"]) = (json!(way.speed), json!(!c.off));
        s["volume"] = json!(f64::from(c.gain.first().map_or(1.0, |g| g.1)) * up);
        if c.gain.len() > 1 {
            let last = self.rate.time_of_frame(cut.end - cut.start);
            let keys = build::within(&c.gain.iter().map(|k| (k.0 - begin, k.1, k.2)).collect(), last, 1.0, |a: f32, b: f32, x| a + (b - a) * x as f32);
            let mut points: Vec<(Time, f64, Option<Handles>)> = keys.iter().map(|k| (k.0, f64::from(k.1), None)).collect();
            if way.curve.is_none() {
                let times: Vec<Time> = (0..=cut.end - cut.start).map(|k| self.rate.time_of_frame(k)).collect();
                let stops: Vec<Time> = c.stops.level.iter().map(|t| *t - begin).collect();
                let level = |t: Time| [f64::from(build::value(&keys, t, 1.0, |a: f32, b: f32, x| a + (b - a) * x as f32))];
                let bent = bent(&times, &stops, level, |a, b| (a[0] - b[0]).abs() / (0.03 * a[0].max(b[0]) + 0.003));
                if bent.len() < points.len() {
                    points = bent.into_iter().map(|(t, [v], h)| (t, v, h.map(|h| h[0]))).collect();
                }
            }
            s["common_keyframes"] = json!([self.keys("KFTypeVolume", points.iter().map(|k| (way.when(k.0), k.1 * up, k.2.map(|h| h.scaled(up)))))]);
        }
        Some(s)
    }

    fn words(&mut self, cut: &Cut<'a>, t: &Title, at: usize) -> Value {
        let target = (us(self.rate.time_of_frame(cut.start).seconds()), us(self.rate.time_of_frame(cut.end).seconds()));
        let color = [t.color[0], t.color[1], t.color[2]].map(|v| f64::from(v.clamp(0.0, 1.0)));
        let hex: String = color.iter().map(|v| format!("{:02x}", (v * 255.0).round() as u8)).collect();
        let family = t.font.as_deref().and_then(rveg_video::font::family);
        let font = family.and_then(|f| rveg_video::font::nearest(f, t.weight, t.italic));
        // The file of a bold face is bold already.
        let bold = t.weight >= 600 && font.is_none_or(|f| f.info.weight < 600);
        let italic = t.italic && font.is_none_or(|f| !f.info.italic);
        let face = font.and_then(rveg_video::font::load);
        let font = font.map(|f| slashes(&f.path)).unwrap_or_default();
        let lines = lines_of(face.as_deref());
        let size = f64::from(t.size) * lines.theirs * self.size.1 / self.size.0 / POINT;
        let spacing = f64::from(t.leading) * lines.ours / lines.theirs - 1.0;
        let content = json!({
            "styles": [{ "fill": { "alpha": 1.0, "content": { "render_type": "solid", "solid": { "alpha": 1.0, "color": color } } }, "font": { "id": "", "path": font }, "range": [0, t.text.encode_utf16().count()], "size": size, "bold": bold, "italic": italic, "underline": false, "strokes": [] }],
            "text": t.text,
        });
        let material = self.material(
            "texts",
            filled(
                &self.shape.text,
                json!({ "alignment": t.align.min(2), "content": content.to_string(), "font_path": font, "font_size": size, "letter_spacing": f64::from(t.tracking) / lines.theirs, "line_spacing": spacing, "text_color": format!("#{hex}") }),
            ),
        );
        let animation = self.material("material_animations", json!({ "animations": [], "multi_language_current": "none", "type": "sticker_animation" }));
        let mut s = self.segment(&material, vec![animation], target, None, at);
        s["visible"] = json!(!cut.clip.off);
        // It goes by its own time.
        let frame = self.size;
        let aside = (f64::from(t.place.0) / 100.0 * frame.0, (f64::from(t.place.1) / 100.0 + f64::from(t.size) * lines.drop) * frame.1);
        let at = |time: Time| {
            let (scale, place, turn) = held(cut.clip, time);
            let (sin, cos) = turn.to_radians().sin_cos();
            let (x, y) = (aside.0 * scale.0, aside.1 * scale.1);
            let place = (place.0 + (x * cos - y * sin) / frame.0, place.1 + (x * sin + y * cos) / frame.1);
            [scale.0, scale.1, 2.0 * place.0, -2.0 * place.1, turn]
        };
        self.moving(&mut s, cut, &Way::plain(), (false, false), at);
        s
    }

    /// How `cut` goes through its media, of this length, and when it is there.
    fn way(&self, cut: &Cut, length: Option<Time>, still: bool) -> (Way, (i64, i64)) {
        let c = cut.clip;
        let target = (us(self.rate.time_of_frame(cut.start).seconds()), us(self.rate.time_of_frame(cut.end).seconds()));
        let long = target.1 - target.0;
        if still {
            return (Way { source: (0, long), ..Way::plain() }, target);
        }
        let begin = self.rate.time_of_frame(cut.start) - c.start;
        let whole = length.map(|l| us(l.seconds()));
        // Never past the end of the media.
        let source = |start: f64, long: f64| {
            let start = us_after(start);
            let long = (long * 1e6).round() as i64;
            match whole.filter(|w| *w > 0) {
                Some(w) => (start.min(w - 1), long.min(w - start.min(w - 1)).max(1)),
                None => (start, long.max(1)),
            }
        };
        match &c.pace {
            Pace::Steady(s) => {
                // What it has no word for is rendered; otherwise, the nearest it knows.
                let s = if *s == 0.0 { 0.1 } else { s.abs().clamp(0.1, 100.0) };
                let source = source((c.take + begin.scale(s)).seconds(), long as f64 / 1e6 * s);
                let s = if (source.1 as f64 / long as f64 / s - 1.0).abs() < 1e-3 { s } else { source.1 as f64 / long as f64 };
                (Way { source, speed: s, curve: None }, target)
            }
            Pace::Changing(keys) => {
                let speeds = Envelope::from_keys(keys.iter().map(|k| Keyframe::new(k.0, k.1.clamp(0.1, 10.0), k.2)));
                let map = VelocityMap::new(speeds);
                let count = cut.end - cut.start;
                let times: Vec<Time> = (0..=count).map(|k| begin + self.rate.time_of_frame(k)).collect();
                let kept = points(&times, |t| [map.velocity_at(t)], |a, b| (a[0] - b[0]).abs() / (0.01 * a[0].max(b[0]) + 0.005));
                // Between two of its points, the speed changes evenly with time.
                let mut at = vec![0.0];
                for k in kept.windows(2) {
                    at.push(at[at.len() - 1] + (k[0].1[0] + k[1].1[0]) / 2.0 * (k[1].0 - k[0].0).seconds());
                }
                let covered = at[at.len() - 1].max(1e-6);
                let mut curve: Vec<(f64, f64)> = kept.iter().zip(&at).map(|(k, x)| (x / covered, k.1[0])).collect();
                if curve.len() == 1 {
                    curve = vec![(0.0, curve[0].1), (1.0, curve[0].1)];
                }
                let source = source(c.take.seconds() + map.source_offset(begin), if at.len() == 1 { map.source_offset(times[count as usize]) - map.source_offset(begin) } else { covered });
                (Way { source, speed: source.1 as f64 / long as f64, curve: Some(curve) }, target)
            }
        }
    }
}

/// How a clip goes through its media.
struct Way {
    /// From where, for how long, in microseconds.
    source: (i64, i64),
    speed: f64,
    /// Its speeds along its part of the media.
    curve: Option<Vec<(f64, f64)>>,
}

impl Way {
    fn plain() -> Way {
        Way { source: (0, 0), speed: 1.0, curve: None }
    }

    /// Where a point is, `t` after the clip starts: in the time of its media.
    fn when(&self, t: Time) -> i64 {
        let x = t.seconds();
        let Some(curve) = &self.curve else { return self.source.0 + us(x * self.speed) };
        let long = self.source.1 as f64 / 1e6;
        let (mut now, mut at) = (0.0, 0.0);
        for k in curve.windows(2) {
            let (dx, a, b) = ((k[1].0 - k[0].0) * long, k[0].1, k[1].1);
            let dt = dx / ((a + b) / 2.0).max(1e-6);
            if now + dt >= x {
                let u = ((x - now) / dt.max(1e-9)).clamp(0.0, 1.0);
                return self.source.0 + us(at + dt * (a * u + (b - a) * u * u / 2.0));
            }
            (now, at) = (now + dt, at + dx);
        }
        self.source.0 + self.source.1
    }
}

/// The scale, the place and the turn of a clip at an instant of its own.
fn held(c: &Clip, t: Time) -> ((f64, f64), (f64, f64), f64) {
    let f = &c.framing;
    let two = |a: (f64, f64), b: (f64, f64), x: f64| (a.0 + (b.0 - a.0) * x, a.1 + (b.1 - a.1) * x);
    (build::value(&f.scale, t, (1.0, 1.0), two), build::value(&f.place, t, (0.0, 0.0), two), build::value(&f.turn, t, 0.0, |a, b, x| a + (b - a) * x))
}

/// How much of a clip is seen at an instant of its own, with its fades.
fn opacity(cut: &Cut, t: Time) -> f64 {
    let c = cut.clip;
    let own = f64::from(build::value(&c.opacity, t, 1.0, |a: f32, b: f32, x| a + (b - a) * x as f32));
    let fade = |p: &Option<&Passage>| p.map_or(Fade::NONE, |p| Fade::new(p.length, p.curve));
    own * f64::from(fade(&cut.fade_in).gain_in(t.max(Time::ZERO)) * fade(&cut.fade_out).gain_out((c.length - t).max(Time::ZERO)))
}

fn placed(s: &mut Value, scale: (f64, f64), place: (f64, f64), turn: f64, alpha: f64, flip: (bool, bool)) {
    let even = (scale.0 - scale.1).abs() < 1e-4 * scale.0.max(1e-3);
    s["clip"] = json!({ "alpha": alpha, "flip": { "horizontal": flip.0, "vertical": flip.1 }, "rotation": turn, "scale": { "x": scale.0, "y": if even { scale.0 } else { scale.1 } }, "transform": { "x": place.0, "y": place.1 } });
    s["uniform_scale"] = json!({ "on": even, "value": if even { scale.0 } else { 1.0 } });
}

/// The corners of what is left of a picture, once this is cut off its sides.
fn whole_crop([left, top, right, bottom]: [f64; 4]) -> Value {
    let (right, bottom) = (1.0 - right, 1.0 - bottom);
    json!({ "lower_left_x": left, "lower_left_y": bottom, "lower_right_x": right, "lower_right_y": bottom, "upper_left_x": left, "upper_left_y": top, "upper_right_x": right, "upper_right_y": top })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_video::{CropRect, PanCrop};
    use crate::exchange::program::{Form, Program};
    use crate::exchange::send::{Sending, send};
    use crate::model::{AudioEvent, MediaSource, Project, ProjectSettings, VideoEvent};
    use crate::runtime::Runtime;
    use crate::subtitles::TITLE;
    use rveg_core::params::values;
    use rveg_core::{Curve, Param};

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("rustyveg-capcut-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }

        fn put(&self, name: &str, value: Value) {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, value.to_string()).unwrap();
        }

        fn read(&self, name: &str) -> Value {
            serde_json::from_slice(&std::fs::read(self.0.join(name)).unwrap()).unwrap()
        }

        /// The project `name` made here of `p`.
        fn sent(&self, p: &Project, name: &str) -> Value {
            let to = Sending { program: Program::CapCut, form: Form::CapCut, to: self.0.join(name), base: None, render: false, texts: true };
            let written = send(p, &Runtime::for_project(p), &to, &Default::default(), &|_, _| {}, &|_, _| panic!("nothing is rendered")).unwrap();
            assert_eq!(written.left.lost(), 0, "{:?}", written.left.lines());
            self.read(&format!("{name}/{CONTENT}"))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// A tall project whose lowest clip is of this color.
    fn project(color: [f32; 4]) -> Project {
        let mut p = Project::new(ProjectSettings { width: 1080, height: 1920, frame_rate: FrameRate::FPS_30, ..Default::default() });
        let color = p.add_media("Color", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", color.into())])), width: 1080, height: 1920 });
        p.add_video_track("V");
        let e = VideoEvent::new(p.new_id(), color, s(0.0), s(4.0));
        p.video_tracks[0].add(e);
        p
    }

    #[test]
    fn a_text_is_as_large_and_as_spaced_as_here() {
        let dir = Folder::new("capcut-texts");
        let mut p = project([0.0; 4]);
        let grows = Param::from_keys([Keyframe::new(s(0.0), 10.0, Curve::Linear), Keyframe::new(s(2.0), 20.0, Curve::Linear)]);
        let text = [("text", ParamValue::Text("One\ntwo".into())), ("size", 10.0.into()), ("center_x", 10.0.into()), ("center_y", 20.0.into()), ("leading", 150.0.into()), ("tracking", 10.0.into())];
        let clip = &mut p.video_tracks[0].events[0];
        clip.length = s(2.0);
        clip.fx.push(PluginRef::new(TITLE, values(text.clone())));
        let mut other = clip.clone();
        other.fx[0].params.insert("size".into(), ParamValue::Float(grows));
        (other.id, other.start) = (p.new_id(), s(2.0));
        p.video_tracks[0].add(other);
        let j = dir.sent(&p, "one");
        let lines = lines_of(rveg_video::font::face("Segoe UI", 600, false).as_deref());
        let texts = j["materials"]["texts"].as_array().unwrap();
        assert_eq!(texts.len(), 2);
        let near = |v: &Value, x: f64| assert!((v.as_f64().unwrap() - x).abs() < 1e-4 * x.abs().max(1.0), "{v} {x}");
        near(&texts[0]["font_size"], 192.0 * lines.theirs / 1080.0 / POINT);
        near(&texts[0]["line_spacing"], 1.5 * lines.ours / lines.theirs - 1.0);
        near(&texts[0]["letter_spacing"], 0.1 / lines.theirs);
        let content: Value = serde_json::from_str(texts[0]["content"].as_str().unwrap()).unwrap();
        assert_eq!((&content["styles"][0]["size"], &content["styles"][0]["range"]), (&texts[0]["font_size"], &json!([0, 7])));
        let clips = j["tracks"].as_array().unwrap().iter().find(|t| t["type"] == "text").unwrap()["segments"].as_array().unwrap();
        near(&clips[0]["clip"]["transform"]["x"], 0.2);
        near(&clips[0]["clip"]["transform"]["y"], -0.4 - 0.2 * lines.drop);
        assert_eq!((&clips[0]["uniform_scale"]["on"], &clips[0]["common_keyframes"]), (&json!(true), &json!([])));
        // The width alone would stretch it there.
        let moving: Vec<&str> = clips[1]["common_keyframes"].as_array().unwrap().iter().map(|k| k["property_type"].as_str().unwrap()).collect();
        assert!(clips[1]["uniform_scale"]["on"] == false && moving.starts_with(&["KFTypeScaleX", "KFTypeScaleY"]), "{moving:?}");
        near(&clips[1]["common_keyframes"][1]["keyframe_list"][0]["values"][0], 0.5);
        // It comes back as it was.
        let back = super::super::build::open(&dir.0.join("one").join(CONTENT), &[], &|_, _| {}).unwrap();
        let clip = back.project.video_tracks.iter().flat_map(|t| &t.events).find(|e| e.start == Time::ZERO && !e.fx.is_empty()).unwrap();
        for (name, was) in text {
            match (&clip.fx[0].params[name], was) {
                (ParamValue::Float(a), ParamValue::Float(b)) => assert!((a.value_at(Time::ZERO) - b.value_at(Time::ZERO)).abs() < 0.05, "{name}: {a:?}"),
                (a, b) => assert_eq!(*a, b),
            }
        }
    }

    #[test]
    fn a_curve_drawn_by_hand_goes_there_and_comes_back() {
        let dir = Folder::new("capcut-curves");
        let mut p = project([0.0, 0.5, 1.0, 1.0]);
        let drawn = |rise: f64, [x1, y1, x2, y2]: [f64; 4]| Curve::Free(Handles::new([x1, y1 * rise], [x2, (y2 - 1.0) * rise]));
        let whole = CropRect::full(1080, 1920);
        let near_it = CropRect { center_x: 400.0, center_y: 800.0, width: 540.0, height: 960.0, rotation: 0.0 };
        let stops = [0.51, 2.0, 3.4].map(s);
        let overshoot = [0.34, 1.56, 0.64, 1.0];
        let clip = &mut p.video_tracks[0].events[0];
        clip.pan_crop = Some(PanCrop::new(Envelope::from_keys([
            Keyframe::new(stops[0], whole, drawn(1.0, overshoot)),
            Keyframe::new(stops[1], near_it, drawn(1.0, [0.8, 0.0, 0.2, 1.0])),
            Keyframe::new(stops[2], whole, Curve::Linear),
        ])));
        clip.opacity = Param::from_keys([Keyframe::new(s(1.0), 1.0, drawn(-0.8, [0.9, 0.0, 0.5, 1.0])), Keyframe::new(s(3.0), 0.2, Curve::Linear)]);
        let clip = clip.clone();
        let j = dir.sent(&p, "one");
        let keys = &j["tracks"][0]["segments"][0]["common_keyframes"];
        assert_eq!(j["tracks"][0]["segments"][0]["uniform_scale"]["on"], false);
        // What the other program draws: between two points, a curve that goes toward their handles.
        let there = |name: &str, t: f64| {
            let of = |v: &Value| v.as_f64().unwrap();
            let list = keys.as_array().unwrap().iter().find(|k| k["property_type"] == name).unwrap()["keyframe_list"].as_array().unwrap();
            let i = list.partition_point(|k| of(&k["time_offset"]) <= t).max(1) - 1;
            let (a, b) = (&list[i], &list[(i + 1).min(list.len() - 1)]);
            let (from, to, low, high) = (of(&a["time_offset"]), of(&b["time_offset"]), of(&a["values"][0]), of(&b["values"][0]));
            if a["curveType"] == "Line" || b["curveType"] == "Line" || to <= from {
                return low + (high - low) * ((t - from) / (to - from).max(1.0)).clamp(0.0, 1.0);
            }
            let cubic = |a: f64, b: f64, c: f64, d: f64, s: f64| (1.0 - s).powi(3) * a + 3.0 * (1.0 - s).powi(2) * s * b + 3.0 * (1.0 - s) * s * s * c + s.powi(3) * d;
            let (x, y) = ([from + of(&a["right_control"]["x"]), to + of(&b["left_control"]["x"])], [low + of(&a["right_control"]["y"]), high + of(&b["left_control"]["y"])]);
            let (mut low_s, mut high_s) = (0.0, 1.0);
            for _ in 0..50 {
                let s = (low_s + high_s) / 2.0;
                if cubic(from, x[0], x[1], to, s) < t { low_s = s } else { high_s = s }
            }
            cubic(low, y[0], y[1], high, low_s)
        };
        let points = |name: &str| keys.as_array().unwrap().iter().find(|k| k["property_type"] == name).unwrap()["keyframe_list"].as_array().unwrap().len();
        assert!(points("KFTypeScaleX") <= 6 && points("KFTypeAlpha") <= 3, "{} and {}", points("KFTypeScaleX"), points("KFTypeAlpha"));
        for k in 0..240 {
            let (t, at) = (f64::from(k) * 1e6 / 60.0, s(f64::from(k) / 60.0));
            let r = clip.pan_crop.as_ref().unwrap().keyed_at(at);
            let scale = 1080.0 / r.width;
            // As high as it is wide: with its width alone, it is stretched there.
            for side in ["KFTypeScaleX", "KFTypeScaleY"] {
                assert!((there(side, t) - scale).abs() < 0.005, "{t}: {side} {} for {scale}", there(side, t));
            }
            assert!((there("KFTypePositionX", t) - (540.0 - r.center_x) * scale / 540.0).abs() < 0.004, "{t}");
            assert!((there("KFTypeAlpha", t) - f64::from(clip.opacity.value_at(at))).abs() < 0.02, "{t}");
        }
        // Opened here, it is the same movement, with as few keyframes.
        let back = super::super::build::open(&dir.0.join("one").join(CONTENT), &[], &|_, _| {}).unwrap();
        let again = &back.project.video_tracks[0].events[0];
        let (frame, opacity) = (again.pan_crop.as_ref().unwrap(), &again.opacity);
        assert!(frame.frame.keys().len() <= 6 && opacity.keys().len() <= 3, "{frame:?} {opacity:?}");
        for t in (0..240).map(|k| s(f64::from(k) / 60.0)) {
            let (is, was) = (frame.keyed_at(t), clip.pan_crop.as_ref().unwrap().keyed_at(t));
            assert!((is.width - was.width).abs() < 8.0 && (is.center_x - was.center_x).abs() < 8.0, "{t:?}: {is:?} for {was:?}");
            assert!((opacity.value_at(t) - clip.opacity.value_at(t)).abs() < 0.03, "{t:?}");
        }
    }

    #[test]
    fn a_sound_in_mono_is_turned_up_there_and_comes_back_as_it_was() {
        if rveg_media::tools().is_none() {
            return;
        }
        let dir = Folder::new("capcut-mono");
        let mut p = project([0.0, 0.5, 1.0, 1.0]);
        for (name, sides) in [("mono", 1), ("stereo", 2)] {
            let path = dir.0.join(format!("{name}.wav"));
            let tone = (0..4 * 48_000).map(|i| (i as f32 * 0.06).sin() * 0.3).collect::<Vec<f32>>();
            std::fs::write(&path, rveg_audio::wav::encode_wav16(&rveg_audio::AudioBuffer::from_channels(vec![tone; sides]), 48_000)).unwrap();
            let media = p.add_media(name, MediaSource::File { path });
            let (still, moves) = (p.new_id(), p.new_id());
            let t = p.add_audio_track(name);
            t.add(AudioEvent { gain_db: -6.0, ..AudioEvent::new(still, media, s(0.0), s(1.0)) });
            t.add(AudioEvent { volume: Some(Param::from_keys([Keyframe::new(s(0.5), 0.0, Curve::Linear), Keyframe::new(s(2.0), -12.0, Curve::Linear)])), ..AudioEvent::new(moves, media, s(1.0), s(2.5)) });
        }
        let j = dir.sent(&p, "one");
        let sounds: Vec<&Value> = j["tracks"].as_array().unwrap().iter().filter(|t| t["type"] == "audio").flat_map(|t| t["segments"].as_array().unwrap()).collect();
        assert_eq!(sounds.len(), 4);
        let level = |s: &Value| s["volume"].as_f64().unwrap();
        let points = |s: &Value| s["common_keyframes"][0]["keyframe_list"].as_array().unwrap().iter().map(|k| k["values"][0].as_f64().unwrap()).collect::<Vec<f64>>();
        // Half as strong; in mono, what is lost there is made up for.
        let up = std::f64::consts::SQRT_2;
        assert!((level(sounds[2]) - 0.501).abs() < 1e-3 && (level(sounds[0]) - 0.501 * up).abs() < 1e-3, "{} {}", level(sounds[2]), level(sounds[0]));
        let (mono, stereo) = (points(sounds[1]), points(sounds[3]));
        assert!(mono.len() == stereo.len() && mono.iter().zip(&stereo).all(|(m, s)| (m - s * up).abs() < 1e-3), "{mono:?} {stereo:?}");
        // Opened here, each is at its own level.
        let back = super::super::build::open(&dir.0.join("one").join(CONTENT), &[], &|_, _| {}).unwrap().project;
        let events: Vec<&AudioEvent> = back.audio_tracks.iter().flat_map(|t| &t.events).collect();
        assert_eq!(events.len(), 4);
        for pair in [[0, 2], [1, 3]] {
            let [m, st] = pair.map(|i| events[i]);
            for t in [0.1, 0.6, 1.2, 2.2].map(s).into_iter().filter(|t| *t < m.length) {
                assert!((m.volume_at(t) - st.volume_at(t)).abs() < 0.05, "{t:?}: {} and {}", m.volume_at(t), st.volume_at(t));
            }
        }
        assert!((events[0].gain_db + 6.0).abs() < 0.02, "{}", events[0].gain_db);
    }

    #[test]
    fn a_project_is_written_as_the_newest_one_there_is() {
        let dir = Folder::new("capcut-shape");
        let p = project([1.0, 0.0, 0.0, 1.0]);
        // None yet: the usual one.
        let first = dir.sent(&p, "first");
        assert!(first["version"].as_i64().unwrap() > 0 && first["extra_info"] == MARK && !dir.0.join("first").join(TIMELINES).exists());
        dir.put(&format!("real/{CONTENT}"), json!({
            "version": 370_000, "new_version": "200.0.0", "id": "SECRET-ID", "name": "Secret Name",
            "new_thing": { "count": 3, "kind": "none", "said": "Secret words", "limit": -1 },
            "materials": { "videos": [{ "check_flag": 77, "path": "D:/secret.mp4", "new_flag": true }], "new_kind": [{ "id": "SECRET" }] },
            "tracks": [{ "type": "video", "attribute": 1, "is_new": true, "segments": [{ "id": "SECRET", "new_clip": 5 }] }]
        }));
        dir.put(&format!("real/{ABOUT}"), json!({ "draft_name": "Secret", "draft_new_version": "200.0.0", "new_about": "Secret" }));
        dir.put(&format!("real/{TIMELINES}/{LIST}"), json!({ "version": 1, "timelines": [{ "id": "SECRET", "name": "Secret" }] }));
        dir.put(&format!("real/{LAYOUT}"), json!({ "activeTimeline": "" }));
        dir.put(&format!("real/{STORE}"), json!({}));
        // One of ours, newer, says nothing more.
        dir.sent(&p, "second");
        let j = dir.sent(&p, "third");
        assert_eq!((&j["version"], &j["new_version"]), (&json!(370_000), &json!("200.0.0")));
        assert_eq!(j["new_thing"], json!({ "count": 0, "kind": "none", "said": "", "limit": -1 }));
        let color = &j["materials"]["videos"][0];
        assert!(color["check_flag"] == 77 && color["new_flag"] == false && color["path"].as_str().unwrap().ends_with("color ff0000.png"), "{color}");
        assert_eq!((&j["materials"]["new_kind"], &j["tracks"][0]["is_new"], &j["tracks"][0]["segments"][0]["new_clip"]), (&json!([]), &json!(false), &json!(0)));
        // Its timeline is in a folder of its own too, that its list says.
        let id = j["id"].as_str().unwrap();
        assert_eq!(dir.read(&format!("third/{TIMELINES}/{id}/{CONTENT}")), j);
        let list = dir.read(&format!("third/{TIMELINES}/{LIST}"));
        assert_eq!((&list["main_timeline_id"], &list["timelines"][0]["id"], list["timelines"].as_array().unwrap().len(), &list["version"]), (&j["id"], &j["id"], 1, &json!(1)));
        assert_eq!(dir.read(&format!("third/{LAYOUT}"))["dockItems"][0]["timelineIds"], json!([id]));
        let about = dir.read(&format!("third/{ABOUT}"));
        assert!(about["draft_name"] == "third" && about["draft_new_version"] == "200.0.0" && about["new_about"] == "" && about["draft_timeline_materials_size_"].as_u64().unwrap() > 0);
        assert_eq!(dir.read(&format!("third/{STORE}"))["draft_virtual_store"][1]["value"][0]["child_id"], about["draft_materials"][0]["value"][0]["id"]);
        // The sign that has it look at them does not stay.
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 4);
        // Nothing of what the other one says.
        for name in [CONTENT, ABOUT] {
            assert!(!std::fs::read_to_string(dir.0.join("third").join(name)).unwrap().to_lowercase().contains("secret"), "{name}");
        }
    }
}
