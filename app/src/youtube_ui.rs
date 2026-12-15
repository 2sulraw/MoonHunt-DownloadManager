//! YouTube Video / Audio Cards (`YouTubeCard`) rendered inside the Downloads list
//! just like GitHub Repo Cards (`github_ui.rs`).
//!
//! Features:
//! - Rounded 88×88 thumbnail preview (loaded asynchronously over HTTP)
//! - Video title + "YouTube" pill + loading ring while scanning formats
//! - Title bar transforms into a live progress bar while downloading, with
//!   hover frosted blur + Pause/Resume and Cancel buttons
//! - Channel, duration, cookie browser toggle (Firefox/Chrome), format/quality
//!   dropdown, Download icon button, and Open Folder button
//! - Right-edge Remove (×) & Re-scan (↻) buttons + scroll-isolated History list
//! - Integrated into `DlEntry` for unified sorting (Date Added, Name, Size, etc.)
//!   and Grab Mode drag-and-drop reordering.

use crate::screens::Ctx;
use crate::state::UiState;
use crate::ui::icons as mi;
use crate::ui::tokens;
use crate::ui::widgets as mk;
use egui::{
    pos2, vec2, Align2, Color32, ColorImage, CornerRadius, FontId, Frame, Margin, Rect, ScrollArea,
    Sense, Stroke, StrokeKind, TextureHandle, Ui,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct YtCardFormat {
    pub format_id: String,
    pub resolution: String,
    pub has_video: bool,
    pub has_audio: bool,
    pub filesize: Option<u64>,
    pub label: String,
    pub requires_merger: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct YouTubeHistoryItem {
    pub label: String,
    pub filename: String,
    pub path: String,
    pub size: u64,
    pub ok: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct YouTubeCard {
    pub id: String,
    pub url: String,
    pub title: String,
    pub thumbnail_url: String,
    pub uploader: String,
    pub duration: u64,
    pub save_dir: String,
    pub browser: String,
    #[serde(default)]
    pub added_at: u64,
    #[serde(skip)]
    pub loading: bool,
    #[serde(skip)]
    pub starting: bool,
    #[serde(skip)]
    pub error: Option<String>,
    #[serde(default)]
    pub formats: Vec<YtCardFormat>,
    #[serde(default)]
    pub merger_available: bool,
    #[serde(default)]
    pub selected_format_idx: usize,
    #[serde(default)]
    pub active_gid: Option<String>,
    #[serde(default)]
    pub tracked_gids: Vec<String>,
    #[serde(default)]
    pub history: Vec<YouTubeHistoryItem>,
}

impl YouTubeCard {
    pub fn new(url: String, save_dir: String, browser: String) -> Self {
        let added_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let id = format!("yt:{added_at}:{}", url.trim());
        Self {
            id,
            url: url.trim().to_owned(),
            title: String::new(),
            thumbnail_url: String::new(),
            uploader: String::new(),
            duration: 0,
            save_dir,
            browser,
            added_at,
            loading: true,
            starting: false,
            error: None,
            formats: Vec::new(),
            merger_available: false,
            selected_format_idx: 0,
            active_gid: None,
            tracked_gids: Vec::new(),
            history: Vec::new(),
        }
    }

    pub fn visible_formats(&self) -> Vec<(usize, &YtCardFormat)> {
        self.formats
            .iter()
            .enumerate()
            .filter(|(_, f)| self.merger_available || !f.requires_merger)
            .collect()
    }
}

pub fn is_youtube_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    let host_part = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .unwrap_or(&lower);
    let host = host_part.split('/').next().unwrap_or("");
    matches!(
        host,
        "youtube.com"
            | "www.youtube.com"
            | "m.youtube.com"
            | "music.youtube.com"
            | "youtu.be"
            | "www.youtu.be"
    )
}

fn storage_path() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("com.werlos.moonhunt-rust")
        .join("youtube_cards.json")
}

pub fn load_all() -> Vec<YouTubeCard> {
    let p = storage_path();
    let Ok(text) = std::fs::read_to_string(p) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn save_all(cards: &[YouTubeCard]) {
    let p = storage_path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(cards) {
        let _ = std::fs::write(p, json);
    }
}

pub fn add_or_focus_youtube(state: &mut UiState, ctx: &Ctx, url: String, save_dir: String) {
    let norm = url.trim().to_owned();
    if let Some(existing) = state
        .youtube_cards
        .iter()
        .find(|c| c.url.eq_ignore_ascii_case(&norm))
        .map(|c| c.id.clone())
    {
        state.screen = crate::state::Screen::Downloads;
        trigger_scan(state, ctx, &existing);
        state.toast(true, "Refreshing YouTube video");
        return;
    }
    let browser = state.media.dl.browser.key().to_owned();
    let card = YouTubeCard::new(norm, save_dir, browser);
    let id = card.id.clone();
    state.youtube_cards.insert(0, card);
    save_all(&state.youtube_cards);
    state.screen = crate::state::Screen::Downloads;
    trigger_scan(state, ctx, &id);
    state.toast(true, "Added YouTube card");
}

pub fn trigger_scan(state: &mut UiState, ctx: &Ctx, card_id: &str) {
    let Some(card) = state.youtube_cards.iter_mut().find(|c| c.id == card_id) else {
        return;
    };
    card.loading = true;
    card.error = None;
    let url = card.url.clone();
    let browser = card.browser.clone();
    let id = card.id.clone();
    ctx.emit("yt-card-scan", move |app| async move {
        let scan_id = format!("ytcard-{}", id);
        match moonhunt_core::ytdlp::scan_yt_formats(app, url, Some(browser), Some(scan_id)).await {
            Ok(val) => Ok(serde_json::json!({ "id": id, "ok": true, "data": val })),
            Err(err) => Ok(serde_json::json!({ "id": id, "ok": false, "error": err })),
        }
    });
}

fn start_download(state: &mut UiState, ctx: &Ctx, card_id: &str) {
    let Some(card) = state.youtube_cards.iter_mut().find(|c| c.id == card_id) else {
        return;
    };
    if card.active_gid.is_some() || card.starting {
        return;
    }
    card.starting = true;
    card.error = None;
    let url = card.url.clone();
    let browser = card.browser.clone();
    let save_dir = if card.save_dir.trim().is_empty() {
        None
    } else {
        Some(card.save_dir.clone())
    };
    let sel = card.formats.get(card.selected_format_idx).cloned();
    let (format, quality, format_id, has_video, has_audio) = if let Some(f) = sel {
        let is_audio_only = !f.has_video && f.has_audio;
        let fmt = if is_audio_only {
            "mp3".to_owned()
        } else {
            "mp4".to_owned()
        };
        (
            fmt,
            if f.resolution.is_empty() {
                None
            } else {
                Some(f.resolution.clone())
            },
            Some(f.format_id),
            Some(f.has_video),
            Some(f.has_audio),
        )
    } else {
        (
            "mp4".to_owned(),
            None,
            Some("best".to_owned()),
            Some(true),
            Some(true),
        )
    };
    let id = card.id.clone();
    ctx.emit("yt-card-dl-started", move |app| async move {
        match moonhunt_core::ytdlp::add_yt_download(
            app,
            url,
            format,
            quality,
            save_dir,
            Some(browser),
            format_id,
            has_video,
            has_audio,
        )
        .await
        {
            Ok(gid) => Ok(serde_json::json!({ "id": id, "ok": true, "gid": gid })),
            Err(err) => Ok(serde_json::json!({ "id": id, "ok": false, "error": err })),
        }
    });
}

pub fn apply_event(state: &mut UiState, name: &str, payload: &serde_json::Value) -> bool {
    match name {
        "yt-card-scan" => {
            let inner = payload.get("data").unwrap_or(payload);
            let id = inner.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let ok = inner.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            if let Some(card) = state.youtube_cards.iter_mut().find(|c| c.id == id) {
                card.loading = false;
                if ok {
                    if let Some(d) = inner.get("data") {
                        if let Some(t) = d.get("title").and_then(|v| v.as_str()) {
                            if !t.is_empty() {
                                card.title = t.to_owned();
                            }
                        }
                        if let Some(th) = d.get("thumbnail").and_then(|v| v.as_str()) {
                            card.thumbnail_url = th.to_owned();
                        }
                        if let Some(up) = d.get("uploader").and_then(|v| v.as_str()) {
                            card.uploader = up.to_owned();
                        }
                        if let Some(dur) = d.get("duration").and_then(|v| v.as_u64()) {
                            card.duration = dur;
                        }
                        card.merger_available = d
                            .get("mergerAvailable")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        if let Some(arr) = d.get("formats").and_then(|v| v.as_array()) {
                            let mut parsed = Vec::new();
                            for f in arr {
                                let fid = f.get("format_id").and_then(|v| v.as_str()).unwrap_or("");
                                if fid.is_empty() {
                                    continue;
                                }
                                parsed.push(YtCardFormat {
                                    format_id: fid.to_owned(),
                                    resolution: f
                                        .get("resolution")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_owned(),
                                    has_video: f
                                        .get("has_video")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false),
                                    has_audio: f
                                        .get("has_audio")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false),
                                    filesize: f.get("filesize").and_then(|v| v.as_u64()),
                                    label: f
                                        .get("label")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or(fid)
                                        .to_owned(),
                                    requires_merger: f
                                        .get("requires_merger")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false),
                                });
                            }
                            card.formats = parsed;
                            // Prefer the synthetic "best" option if present, else index 0
                            if let Some(best_idx) =
                                card.formats.iter().position(|f| f.format_id == "best")
                            {
                                card.selected_format_idx = best_idx;
                            } else {
                                card.selected_format_idx = 0;
                            }
                        }
                        card.error = None;
                    }
                } else {
                    card.error = Some(
                        inner
                            .get("error")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Failed to scan YouTube video")
                            .to_owned(),
                    );
                }
            }
            save_all(&state.youtube_cards);
            true
        }
        "yt-card-dl-started" => {
            let inner = payload.get("data").unwrap_or(payload);
            let id = inner.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let ok = inner.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            if let Some(card) = state.youtube_cards.iter_mut().find(|c| c.id == id) {
                card.starting = false;
                if ok {
                    let gid = inner
                        .get("gid")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    if !gid.is_empty() {
                        card.active_gid = Some(gid.clone());
                        if !card.tracked_gids.contains(&gid) {
                            card.tracked_gids.push(gid);
                        }
                    }
                } else {
                    let err = inner
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("YouTube download failed")
                        .to_owned();
                    card.error = Some(err.clone());
                    state.toast(false, err);
                }
            }
            save_all(&state.youtube_cards);
            true
        }
        _ => false,
    }
}

// ── Thumbnail cache ────────────────────────────────────────────────────────

enum ThumbEntry {
    Loading,
    Ready(ColorImage),
    Uploaded,
    Failed,
}

static YT_THUMB_CACHE: OnceLock<Mutex<HashMap<String, ThumbEntry>>> = OnceLock::new();

fn thumb_cache() -> &'static Mutex<HashMap<String, ThumbEntry>> {
    YT_THUMB_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn draw_thumbnail(
    ui: &mut Ui,
    rect: Rect,
    thumb_url: &str,
    corner_radius: u8,
    p: &tokens::Palette,
) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let ctx = ui.ctx().clone();
    if !thumb_url.is_empty() {
        let tex_id = egui::Id::unique(("yt-thumb-tex", thumb_url));
        if let Some(tex) = ctx.data_mut(|d| d.get_temp::<TextureHandle>(tex_id)) {
            ui.painter().image(
                tex.id(),
                rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(corner_radius),
                Stroke::new(1.0, Color32::from_white_alpha(28)),
                StrokeKind::Inside,
            );
            return;
        }
        enum Act {
            Spawn,
            Upload(ColorImage),
            Skip,
        }
        let act = {
            let mut map = thumb_cache().lock().unwrap_or_else(|e| e.into_inner());
            if matches!(map.get(thumb_url), Some(ThumbEntry::Ready(_))) {
                if let Some(ThumbEntry::Ready(img)) =
                    map.insert(thumb_url.to_owned(), ThumbEntry::Uploaded)
                {
                    Act::Upload(img)
                } else {
                    Act::Skip
                }
            } else {
                match map.get(thumb_url) {
                    None => {
                        map.insert(thumb_url.to_owned(), ThumbEntry::Loading);
                        Act::Spawn
                    }
                    _ => Act::Skip,
                }
            }
        };
        match act {
            Act::Upload(img) => {
                let tex = ctx.load_texture(
                    format!("yt-thumb-{thumb_url}"),
                    img,
                    egui::TextureOptions::LINEAR,
                );
                ctx.data_mut(|d| d.insert_temp(tex_id, tex.clone()));
                ui.painter().image(
                    tex.id(),
                    rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
                ui.painter().rect_stroke(
                    rect,
                    CornerRadius::same(corner_radius),
                    Stroke::new(1.0, Color32::from_white_alpha(28)),
                    StrokeKind::Inside,
                );
                return;
            }
            Act::Spawn => {
                let url_bg = thumb_url.to_owned();
                let ctx_bg = ctx.clone();
                std::thread::spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build();
                    let decoded = rt.ok().and_then(|rt| {
                        let first = rt
                            .block_on(moonhunt_core::github::fetch_avatar_bytes(&url_bg, None))
                            .ok()
                            .and_then(|b| decode_rounded_thumb(&b));
                        if first.is_some() {
                            return first;
                        }
                        if url_bg.contains("maxresdefault.jpg") {
                            let hq = url_bg.replace("maxresdefault.jpg", "hqdefault.jpg");
                            return rt
                                .block_on(moonhunt_core::github::fetch_avatar_bytes(&hq, None))
                                .ok()
                                .and_then(|b| decode_rounded_thumb(&b));
                        }
                        None
                    });
                    let entry = decoded.map(ThumbEntry::Ready).unwrap_or(ThumbEntry::Failed);
                    let mut map = thumb_cache().lock().unwrap_or_else(|e| e.into_inner());
                    map.insert(url_bg, entry);
                    ctx_bg.request_repaint();
                });
            }
            Act::Skip => {}
        }
    }
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(corner_radius),
        mk::blend(p.bg_card, Color32::from_rgb(239, 68, 68), 0.08),
    );
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(corner_radius),
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
    mi::paint_centered(
        ui.painter(),
        rect.center(),
        "play_circle",
        30.0,
        Color32::from_rgb(239, 83, 80),
    );
}

fn decode_rounded_thumb(bytes: &[u8]) -> Option<ColorImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let sz = 128u32;
    let rgba = img
        .resize_to_fill(sz, sz, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let mut raw = rgba.into_raw();
    let r = 16.0f32;
    let s = sz as f32;
    for y in 0..sz {
        for x in 0..sz {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let dx = if fx < r {
                r - fx
            } else if fx > s - r {
                fx - (s - r)
            } else {
                0.0
            };
            let dy = if fy < r {
                r - fy
            } else if fy > s - r {
                fy - (s - r)
            } else {
                0.0
            };
            if dx > 0.0 && dy > 0.0 {
                let d = (dx * dx + dy * dy).sqrt();
                if d > r {
                    let idx = ((y * sz + x) * 4) as usize;
                    raw[idx + 3] = 0;
                } else if d > r - 1.0 {
                    let idx = ((y * sz + x) * 4) as usize;
                    raw[idx + 3] = ((raw[idx + 3] as f32) * (r - d)) as u8;
                }
            }
        }
    }
    Some(ColorImage::from_rgba_unmultiplied(
        [sz as usize, sz as usize],
        &raw,
    ))
}

fn fmt_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn fmt_bytes(b: u64) -> String {
    const KB: f64 = 1024.0;
    let f = b as f64;
    if f >= KB * KB * KB {
        format!("{:.2} GB", f / (KB * KB * KB))
    } else if f >= KB * KB {
        format!("{:.1} MB", f / (KB * KB))
    } else if f >= KB {
        format!("{:.0} KB", f / KB)
    } else {
        format!("{b} B")
    }
}

// ── Card Rendering ────────────────────────────────────────────────────────

pub fn draw_single_youtube_card(
    state: &mut UiState,
    ctx: &Ctx,
    ui: &mut Ui,
    w: f32,
    card_id: &str,
) {
    let p = mk::pal();
    let Some(snapshot) = state.youtube_cards.iter().find(|c| c.id == card_id).cloned() else {
        return;
    };

    // Sync active_gid against state.downloads
    let active_vm = snapshot
        .active_gid
        .as_deref()
        .and_then(|gid| state.downloads.iter().find(|d| d.gid == gid))
        .cloned();

    if let Some(ref vm) = active_vm {
        if matches!(
            vm.status,
            crate::state::Status::Complete | crate::state::Status::Error | crate::state::Status::Removed
        ) {
            let ok = vm.status == crate::state::Status::Complete;
            let fname = vm.filename.clone();
            let fpath = vm.path.clone();
            let fsize = vm.total;
            if let Some(card) = state.youtube_cards.iter_mut().find(|c| c.id == card_id) {
                card.active_gid = None;
                if ok {
                    card.history.insert(
                        0,
                        YouTubeHistoryItem {
                            label: fname.clone(),
                            filename: fname,
                            path: fpath,
                            size: fsize,
                            ok: true,
                        },
                    );
                }
            }
            save_all(&state.youtube_cards);
        }
    }

    let mut want_refresh = false;
    let mut want_open_batch = false;
    let mut want_remove = false;
    let mut want_download = false;
    let mut want_toggle_browser = false;
    let mut new_format_idx: Option<usize> = None;
    let mut open_folder_path: Option<String> = None;
    let mut want_toggle_pause = false;
    let mut want_cancel_dl = false;

    let rect_id = egui::Id::unique(("yt-card-rect", card_id));
    let prev_rect = ui.data(|d| d.get_temp::<Rect>(rect_id));

    let sense = if state.grab_enabled {
        Sense::click_and_drag()
    } else {
        Sense::click()
    };
    let bg_resp = prev_rect.map(|r| ui.interact(r, egui::Id::unique(("yt-card-bg", card_id)), sense));
    if state.grab_enabled
        && bg_resp.as_ref().is_some_and(|r| r.hovered())
        && state.drag_gid.is_none()
        && state.drag_group.is_none()
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    if state.grab_enabled && bg_resp.as_ref().is_some_and(|r| r.drag_started()) {
        state.drag_gid = Some(card_id.to_owned());
        state.drag_from_group = None;
    }
    if state.grab_enabled && bg_resp.as_ref().is_some_and(|r| r.drag_stopped()) {
        state.drag_gid = None;
        crate::screens::downloads::drop_card(state, ctx, ui, card_id, None);
    }
    if bg_resp.as_ref().is_some_and(|r| r.secondary_clicked()) {
        state.card_cm_open = true;
        state.card_cm_kind = Some(crate::state::CardKind::YouTube);
        state.card_cm_id = Some(card_id.to_owned());
        state.card_cm_pos = ui
            .ctx()
            .pointer_interact_pos()
            .or_else(|| prev_rect.map(|r| r.center()))
            .unwrap_or_else(|| egui::pos2(200.0, 200.0));
    }
    if state.focus_gid.as_deref() == Some(card_id) {
        state.focus_gid = None;
        if let Some(r) = prev_rect {
            ui.scroll_to_rect(r, Some(egui::Align::Center));
        }
    }

    let card_hovered = prev_rect
        .is_some_and(|r| ui.ctx().pointer_latest_pos().is_some_and(|q| r.contains(q)));
    let press = ui.ctx().animate_bool_with_time(
        egui::Id::unique(("yt-card-press", card_id)),
        bg_resp
            .as_ref()
            .is_some_and(|r| r.is_pointer_button_down_on()),
        0.10,
    );
    if press > 0.0 {
        ui.ctx().request_repaint();
    }
    let is_being_dragged = state.drag_gid.as_deref() == Some(card_id);
    let is_drop_hover = state.drag_gid.as_deref().is_some_and(|g| g != card_id)
        && prev_rect.is_some_and(|r| ui.ctx().pointer_latest_pos().is_some_and(|q| r.contains(q)));

    let mut border = if is_drop_hover {
        p.accent
    } else if card_hovered {
        mk::blend(p.bg_card, p.accent, 0.18)
    } else {
        p.border
    };
    if press > 0.0 {
        border = mk::blend(border, p.accent, 0.45 * press);
    }

    if state.view_compact {
        const COMPACT_H: f32 = 48.0;
        let expand_id = egui::Id::unique(("yt-compact-expanded", card_id));
        let mut expanded = ui.data(|d| d.get_temp::<bool>(expand_id)).unwrap_or(false);
        let has_hist = !snapshot.history.is_empty();
        let yt_red = Color32::from_rgb(239, 83, 80);
        let disp_title = if snapshot.title.is_empty() {
            snapshot.url.clone()
        } else {
            snapshot.title.clone()
        };

        if !expanded {
            let (slot_rect, _) = ui.allocate_exact_size(vec2(w, COMPACT_H), Sense::hover());
            ui.data_mut(|d| d.insert_temp(egui::Id::unique("dl_card_rect").with(card_id), slot_rect));
            let lift_y = if is_being_dragged {
                0.0
            } else if card_hovered {
                -1.0
            } else {
                0.0
            } + 1.6 * press;
            let card_rect = slot_rect.translate(vec2(0.0, lift_y));

            ui.painter().rect_filled(card_rect, CornerRadius::same(8), p.bg_card);
            ui.painter().rect_stroke(
                card_rect,
                CornerRadius::same(8),
                Stroke::new(1.0, border),
                StrokeKind::Inside,
            );
            if is_being_dragged {
                ui.painter().rect_filled(
                    card_rect,
                    CornerRadius::same(8),
                    p.bg_surface.gamma_multiply(0.45),
                );
            }

            let title_cy = card_rect.min.y + 15.5;
            let meta_cy = card_rect.min.y + 33.5;
            let row_cy = card_rect.min.y + 24.0;
            let x0 = card_rect.min.x + 12.0;
            let actions_w = 4.0 * 26.0 + 3.0 * 2.0;
            let actions_x = card_rect.max.x - 12.0 - actions_w;
            let text_max = (actions_x - 12.0 - x0).max(80.0);

            if let Some(ref vm) = active_vm {
                let box_w = text_max.min(280.0);
                let box_rect = Rect::from_min_size(pos2(x0, title_cy - 10.0), vec2(box_w, 20.0));
                ui.painter().rect_filled(box_rect, CornerRadius::same(5), p.bg_surface);
                ui.painter().rect_stroke(
                    box_rect,
                    CornerRadius::same(5),
                    Stroke::new(1.0, p.border),
                    StrokeKind::Inside,
                );
                paint_yt_progress(
                    ui,
                    box_rect,
                    card_id,
                    vm,
                    &p,
                    &mut want_toggle_pause,
                    &mut want_cancel_dl,
                );
            } else {
                let tf = FontId::new(12.5, tokens::typography::semibold_family());
                let shaped_title = crate::rtl::truncate(&disp_title, |s| {
                    ui.painter()
                        .layout_no_wrap(s.to_owned(), tf.clone(), p.text)
                        .size()
                        .x
                        <= text_max
                });
                ui.painter().text(pos2(x0, title_cy), Align2::LEFT_CENTER, shaped_title, tf, p.text);
            }

            // Meta line: YouTube label + loading ring / uploader + duration
            let pill_r = Rect::from_min_size(pos2(x0, meta_cy - 7.0), vec2(46.0, 14.0));
            ui.painter().rect_filled(
                pill_r,
                CornerRadius::same(4),
                mk::blend(p.bg_card, yt_red, 0.16),
            );
            ui.painter().text(
                pill_r.center(),
                Align2::CENTER_CENTER,
                "YouTube",
                FontId::new(9.0, tokens::typography::semibold_family()),
                yt_red,
            );
            let mut mx = pill_r.max.x + 8.0;
            if snapshot.loading || snapshot.starting {
                let c = pos2(mx + 6.0, meta_cy);
                let t = ui.input(|i| i.time) as f32;
                let rot = t * 3.4;
                let sweep = 0.75 + 1.85 * (0.5 + 0.5 * (t * 2.4).sin());
                let mut pts = Vec::with_capacity(18);
                for i in 0..=17 {
                    let a = rot + sweep * (i as f32 / 17.0);
                    pts.push(pos2(c.x + 5.0 * a.cos(), c.y + 5.0 * a.sin()));
                }
                ui.painter().add(egui::Shape::line(pts, Stroke::new(1.8, p.accent_strong)));
                ui.ctx().request_repaint();
                mx += 18.0;
            }
            if let Some(err) = &snapshot.error {
                let meta_clip = Rect::from_min_max(
                    pos2(mx, meta_cy - 8.0),
                    pos2((actions_x - 8.0).max(mx + 20.0), meta_cy + 8.0),
                );
                ui.painter().with_clip_rect(meta_clip).text(
                    pos2(mx, meta_cy),
                    Align2::LEFT_CENTER,
                    err,
                    FontId::proportional(10.0),
                    p.status_error,
                );
            } else if !snapshot.uploader.is_empty() || snapshot.duration > 0 || has_hist {
                let dur_s = if snapshot.duration > 0 {
                    format!(" · {}", fmt_duration(snapshot.duration))
                } else {
                    String::new()
                };
                let hist_s = if has_hist {
                    format!(" · {} files", snapshot.history.len())
                } else {
                    String::new()
                };
                let meta_s = format!(
                    "{}{}{}",
                    crate::rtl::visual(&snapshot.uploader),
                    dur_s,
                    hist_s
                );
                let meta_clip = Rect::from_min_max(
                    pos2(mx, meta_cy - 8.0),
                    pos2((actions_x - 8.0).max(mx + 20.0), meta_cy + 8.0),
                );
                ui.painter().with_clip_rect(meta_clip).text(
                    pos2(mx, meta_cy),
                    Align2::LEFT_CENTER,
                    meta_s.trim_start_matches(" · "),
                    FontId::proportional(10.0),
                    p.text_muted,
                );
            }

            // Right-aligned 26×26 action wells (expand + checklist + refresh + remove)
            let act_rect = Rect::from_min_size(pos2(actions_x, row_cy - 13.0), vec2(actions_w, 26.0));
            let mut act_ui = ui.new_child(egui::UiBuilder::new().max_rect(act_rect));
            act_ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
                if icon_well(ui, "expand_more", "Expand card", p.accent_strong, &p) {
                    expanded = true;
                    ui.data_mut(|d| d.insert_temp(expand_id, expanded));
                }
                if icon_well(ui, "checklist", "Select formats to download", p.accent_strong, &p) {
                    want_open_batch = true;
                }
                if icon_well(ui, "refresh", "Re-scan formats", p.text, &p) {
                    want_refresh = true;
                }
                if icon_well(ui, "close", "Remove YouTube card", p.status_error, &p) {
                    want_remove = true;
                }
            });

            ui.data_mut(|d| d.insert_temp(rect_id, slot_rect));
            if let Some(ref br) = bg_resp {
                crate::github_ui::gh_card_ripple(ui, card_id, card_rect, br, p.accent);
            }
        } else {
            let vis_hist = if has_hist { snapshot.history.len().min(5) } else { 0 };
            let hist_row_h = 28.0_f32;
            let hist_gap = 4.0_f32;
            let container_fill = mk::blend(p.bg_card, yt_red, if card_hovered { 0.06 } else { 0.03 });
            let container_border = if is_drop_hover {
                p.accent
            } else if card_hovered {
                mk::blend(p.border, yt_red, 0.34)
            } else {
                mk::blend(p.border, yt_red, 0.20)
            };
            let container_border = if press > 0.0 {
                mk::blend(container_border, p.accent, 0.45 * press)
            } else {
                container_border
            };

            let frame_resp = Frame::new()
                .fill(container_fill)
                .stroke(Stroke::new(1.0, container_border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    let inner_w = (w - 26.0).max(200.0);
                    ui.set_min_width(inner_w);
                    ui.set_max_width(inner_w);
                    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);

                    // Row 1: Title / live progress bar + YouTube pill + spinner + uploader/duration | collapse + action icons
                    ui.horizontal(|ui| {
                        let actions_w = 112.0;
                        let left_w = (inner_w - actions_w - 12.0).max(160.0);
                        ui.allocate_ui_with_layout(
                            vec2(left_w, 26.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                                let box_w = (left_w * 0.50).clamp(150.0, 300.0);
                                let box_h = 24.0;
                                if let Some(ref vm) = active_vm {
                                    let cr = ui.visuals().widgets.inactive.corner_radius;
                                    let (box_rect, box_resp) = ui.allocate_exact_size(
                                        vec2(box_w, box_h),
                                        Sense::hover(),
                                    );
                                    ui.painter().rect_filled(
                                        box_rect,
                                        cr,
                                        ui.visuals().widgets.inactive.bg_fill,
                                    );
                                    ui.painter().rect_stroke(
                                        box_rect,
                                        cr,
                                        Stroke::new(1.0, p.border),
                                        StrokeKind::Inside,
                                    );
                                    paint_yt_progress(
                                        ui,
                                        box_rect,
                                        card_id,
                                        vm,
                                        &p,
                                        &mut want_toggle_pause,
                                        &mut want_cancel_dl,
                                    );
                                    box_resp.on_hover_text(disp_title.as_str());
                                } else {
                                    let tf = FontId::new(12.5, tokens::typography::semibold_family());
                                    let shaped_title = crate::rtl::truncate(&disp_title, |s| {
                                        ui.painter()
                                            .layout_no_wrap(s.to_owned(), tf.clone(), p.text)
                                            .size()
                                            .x
                                            <= box_w
                                    });
                                    let lbl_resp = ui.add_sized(
                                        vec2(box_w, box_h),
                                        egui::Label::new(
                                            egui::RichText::new(shaped_title)
                                                .size(12.5)
                                                .strong()
                                                .color(p.text),
                                        )
                                        .selectable(false),
                                    );
                                    if disp_title.len() > 24 {
                                        lbl_resp.on_hover_text(crate::rtl::visual(&disp_title));
                                    }
                                }

                                let yt_bg = mk::blend(p.bg_card, yt_red, 0.16);
                                let (pr, _) = ui.allocate_exact_size(vec2(48.0, 17.0), Sense::hover());
                                ui.painter().rect_filled(pr, CornerRadius::same(99), yt_bg);
                                ui.painter().text(
                                    pr.center(),
                                    Align2::CENTER_CENTER,
                                    "YouTube",
                                    FontId::new(9.5, tokens::typography::semibold_family()),
                                    yt_red,
                                );

                                if snapshot.loading || snapshot.starting {
                                    let (rr, _) =
                                        ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                                    let t = ui.input(|i| i.time) as f32;
                                    let rot = t * 3.4;
                                    let sweep = 0.75 + 1.85 * (0.5 + 0.5 * (t * 2.4).sin());
                                    let mut pts = Vec::with_capacity(18);
                                    for i in 0..=17 {
                                        let a = rot + sweep * (i as f32 / 17.0);
                                        pts.push(pos2(
                                            rr.center().x + 5.5 * a.cos(),
                                            rr.center().y + 5.5 * a.sin(),
                                        ));
                                    }
                                    ui.painter().add(egui::Shape::line(
                                        pts,
                                        Stroke::new(2.0, p.accent_strong),
                                    ));
                                    ui.ctx().request_repaint();
                                }

                                if !snapshot.uploader.is_empty() || snapshot.duration > 0 {
                                    let dur_s = if snapshot.duration > 0 {
                                        format!(" · {}", fmt_duration(snapshot.duration))
                                    } else {
                                        String::new()
                                    };
                                    let meta_s = format!(
                                        "{}{}",
                                        crate::rtl::visual(&snapshot.uploader),
                                        dur_s
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(meta_s)
                                                .size(11.0)
                                                .color(p.text_muted),
                                        )
                                        .truncate(),
                                    );
                                }
                            },
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
                            if icon_well(ui, "close", "Remove YouTube card", p.status_error, &p) {
                                want_remove = true;
                            }
                            if icon_well(ui, "refresh", "Re-scan formats", p.text, &p) {
                                want_refresh = true;
                            }
                            if icon_well(
                                ui,
                                "checklist",
                                "Select formats to download",
                                p.accent_strong,
                                &p,
                            ) {
                                want_open_batch = true;
                            }
                            if icon_well(ui, "expand_less", "Collapse card", p.accent_strong, &p) {
                                expanded = false;
                                ui.data_mut(|d| d.insert_temp(expand_id, expanded));
                            }
                        });
                    });

                    // Row 2: Browser cookie pill + Quality dropdown + Download button + Open folder button
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                        let row_h = 24.0_f32;
                        let is_ff = snapshot.browser == "firefox";
                        let (br, bresp) = ui.allocate_exact_size(vec2(62.0, row_h), Sense::click());
                        let bbg = if bresp.hovered() {
                            mk::blend(p.bg_card, p.accent, 0.18)
                        } else {
                            p.bg_surface
                        };
                        ui.painter().rect_filled(br, CornerRadius::same(7), bbg);
                        ui.painter().rect_stroke(
                            br,
                            CornerRadius::same(7),
                            Stroke::new(1.0, p.border),
                            StrokeKind::Inside,
                        );
                        ui.painter().text(
                            br.center(),
                            Align2::CENTER_CENTER,
                            if is_ff { "Firefox" } else { "Chrome" },
                            FontId::new(10.5, tokens::typography::semibold_family()),
                            p.text,
                        );
                        if bresp.clicked() {
                            want_toggle_browser = true;
                        }
                        bresp.on_hover_text("Click to switch browser cookies & re-scan");

                        let visible = snapshot.visible_formats();
                        let cur_label = snapshot
                            .formats
                            .get(snapshot.selected_format_idx)
                            .map(|f| f.label.clone())
                            .unwrap_or_else(|| "Best quality".to_owned());
                        let fmt_w = (inner_w - 62.0 - 6.0 - 26.0 - 6.0 - 32.0).clamp(110.0, 230.0);
                        ui.allocate_ui_with_layout(
                            vec2(fmt_w, row_h),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                egui::ComboBox::from_id_salt(("yt-fmt-c", card_id))
                                    .selected_text(
                                        egui::RichText::new(cur_label).size(11.5).color(p.text),
                                    )
                                    .width(fmt_w)
                                    .show_ui(ui, |ui| {
                                        for (idx, fmt) in visible {
                                            let sz = fmt
                                                .filesize
                                                .map(|b| format!(" · {}", fmt_bytes(b)))
                                                .unwrap_or_default();
                                            let row_txt = format!("{}{}", fmt.label, sz);
                                            if ui
                                                .selectable_label(
                                                    idx == snapshot.selected_format_idx,
                                                    row_txt,
                                                )
                                                .clicked()
                                            {
                                                new_format_idx = Some(idx);
                                            }
                                        }
                                    });
                            },
                        );

                        let busy = active_vm.is_some() || snapshot.starting;
                        let (dl_r, dl_resp) = ui.allocate_exact_size(vec2(26.0, row_h), Sense::click());
                        let dl_bg = if busy {
                            mk::blend(p.bg_card, p.accent, 0.08)
                        } else if dl_resp.hovered() {
                            p.accent_strong
                        } else {
                            p.accent
                        };
                        ui.painter().rect_filled(dl_r, CornerRadius::same(7), dl_bg);
                        mi::paint_centered(
                            ui.painter(),
                            dl_r.center(),
                            if busy { "hourglass_top" } else { "download" },
                            15.0,
                            Color32::WHITE,
                        );
                        if dl_resp.clicked() && !busy {
                            want_download = true;
                        }
                        dl_resp.on_hover_text("Download selected format");

                        if let Some(first_ok) =
                            snapshot.history.iter().find(|h| h.ok && !h.path.is_empty())
                        {
                            let (fr, fresp) = ui.allocate_exact_size(vec2(26.0, row_h), Sense::click());
                            let fbg = if fresp.hovered() {
                                mk::blend(p.bg_card, p.accent, 0.20)
                            } else {
                                p.bg_surface
                            };
                            ui.painter().rect_filled(fr, CornerRadius::same(7), fbg);
                            ui.painter().rect_stroke(
                                fr,
                                CornerRadius::same(7),
                                Stroke::new(1.0, p.border),
                                StrokeKind::Inside,
                            );
                            mi::paint_centered(
                                ui.painter(),
                                fr.center(),
                                "folder_open",
                                14.0,
                                p.text,
                            );
                            if fresp.clicked() {
                                open_folder_path = Some(first_ok.path.clone());
                            }
                            fresp.on_hover_text("Open download folder");
                        }

                        if let Some(err) = &snapshot.error {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(err).size(11.0).color(p.status_error),
                                )
                                .truncate(),
                            );
                        }
                    });

                    // History underneath like group child cards
                    if vis_hist > 0 {
                        ui.add_space(4.0);
                        let scroll_h = vis_hist as f32 * hist_row_h + (vis_hist as f32 - 1.0) * hist_gap;
                        let hist_key = egui::Id::unique(("yt-hist-as", card_id));
                        let mut sa = ScrollArea::vertical()
                            .id_salt(("yt-hist-c", card_id))
                            .max_height(scroll_h)
                            .auto_shrink([false, true]);
                        if let Some(y) = crate::github_ui::take_hist_autoscroll_y(ui.ctx(), hist_key) {
                            sa = sa.vertical_scroll_offset(y);
                        }
                        let sa_out = sa
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing = vec2(0.0, hist_gap);
                                for (hidx, item) in snapshot.history.iter().enumerate() {
                                    let row_w = ui.available_width();
                                    let (row_r, row_resp) =
                                        ui.allocate_exact_size(vec2(row_w, hist_row_h), Sense::click());
                                    let hov_t = ui.ctx().animate_bool_with_time(
                                        egui::Id::unique(("yt-chrow", card_id, hidx)),
                                        row_resp.hovered(),
                                        0.14,
                                    );
                                    let row_bg = if hov_t > 0.01 {
                                        mk::blend(p.bg_card, p.accent, 0.10 * hov_t)
                                    } else {
                                        p.bg_card
                                    };
                                    let row_bd = if hov_t > 0.01 {
                                        mk::blend(p.border, p.accent, 0.25 * hov_t)
                                    } else {
                                        p.border
                                    };
                                    ui.painter().rect_filled(row_r, CornerRadius::same(6), row_bg);
                                    ui.painter().rect_stroke(
                                        row_r,
                                        CornerRadius::same(6),
                                        Stroke::new(1.0, row_bd),
                                        StrokeKind::Inside,
                                    );
                                    crate::github_ui::gh_card_ripple(
                                        ui,
                                        &format!("{card_id}-ch-{hidx}"),
                                        row_r,
                                        &row_resp,
                                        p.accent,
                                    );

                                    let tag_r = Rect::from_min_size(
                                        pos2(row_r.min.x + 8.0, row_r.center().y - 7.5),
                                        vec2(26.0, 15.0),
                                    );
                                    ui.painter().rect_filled(
                                        tag_r,
                                        CornerRadius::same(99),
                                        mk::blend(p.bg_card, p.status_complete, 0.14),
                                    );
                                    ui.painter().text(
                                        tag_r.center(),
                                        Align2::CENTER_CENTER,
                                        "VID",
                                        FontId::new(9.0, tokens::typography::semibold_family()),
                                        p.status_complete,
                                    );

                                    let size_s = if item.ok && item.size > 0 {
                                        fmt_bytes(item.size)
                                    } else if !item.ok {
                                        "Failed".to_owned()
                                    } else {
                                        String::new()
                                    };
                                    let sf = FontId::proportional(10.5);
                                    let sw = if size_s.is_empty() {
                                        0.0
                                    } else {
                                        ui.painter()
                                            .layout_no_wrap(size_s.clone(), sf.clone(), p.text_dim)
                                            .size()
                                            .x
                                            + 12.0
                                    };
                                    if !size_s.is_empty() {
                                        ui.painter().text(
                                            pos2(row_r.max.x - 8.0, row_r.center().y),
                                            Align2::RIGHT_CENTER,
                                            size_s,
                                            sf,
                                            if item.ok { p.text_dim } else { p.status_error },
                                        );
                                    }
                                    let name_x = tag_r.max.x + 8.0;
                                    let name_max = (row_r.max.x - 8.0 - sw - name_x).max(40.0);
                                    let name_clip = Rect::from_min_max(
                                        pos2(name_x, row_r.min.y),
                                        pos2(name_x + name_max, row_r.max.y),
                                    );
                                    ui.painter().with_clip_rect(name_clip).text(
                                        pos2(name_x, row_r.center().y),
                                        Align2::LEFT_CENTER,
                                        crate::rtl::visual(&item.filename),
                                        FontId::proportional(11.0),
                                        if item.ok { p.text } else { p.status_error },
                                    );
                                    if row_resp.double_clicked() && item.ok && !item.path.is_empty() {
                                        open_folder_path = Some(item.path.clone());
                                    }
                                    crate::github_ui::history_hover_tooltip(
                                        ui,
                                        row_resp,
                                        ("yt-chist-hov", card_id, hidx),
                                        &item.filename,
                                        item.ok && !item.path.is_empty(),
                                    );
                                }
                            });
                        if crate::github_ui::apply_hist_autoscroll(
                            ui.ctx(),
                            hist_key,
                            sa_out.state,
                            sa_out.content_size.y,
                            sa_out.inner_rect.height(),
                            sa_out.inner_rect,
                        ) || (ui.rect_contains_pointer(sa_out.inner_rect)
                            && snapshot.history.len() > vis_hist)
                        {
                            ui.ctx().input_mut(|i| {
                                i.smooth_scroll_delta = egui::Vec2::ZERO;
                            });
                        }
                    }
                });
            let slot_rect = frame_resp.response.rect;
            ui.data_mut(|d| d.insert_temp(egui::Id::unique("dl_card_rect").with(card_id), slot_rect));
            ui.data_mut(|d| d.insert_temp(rect_id, slot_rect));
            if let Some(ref br) = bg_resp {
                crate::github_ui::gh_card_ripple(ui, card_id, slot_rect, br, p.accent);
            }
        }
    } else {
    let (slot_rect, _) = ui.allocate_exact_size(vec2(w, 120.6), Sense::hover());
    ui.data_mut(|d| d.insert_temp(egui::Id::unique("dl_card_rect").with(card_id), slot_rect));
    let lift_y = if is_being_dragged {
        0.0
    } else if card_hovered {
        -1.0
    } else {
        0.0
    } + 1.6 * press;
    let card_rect = slot_rect.translate(vec2(0.0, lift_y));

    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(card_rect));
    child.scope_builder(egui::UiBuilder::new().max_rect(card_rect), |ui| {
        Frame::new()
            .fill(p.bg_card)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_min_width((w - 26.0).max(200.0));
                ui.set_max_width((w - 26.0).max(200.0));
                ui.set_min_height(94.6);
                ui.set_max_height(94.6);

                let inner_w = ui.available_width();
                let show_hist_side = inner_w >= 540.0;
                let hist_w = if show_hist_side {
                    (inner_w * 0.24).clamp(155.0, 215.0)
                } else {
                    0.0
                };
                let right_edge_w = if show_hist_side { hist_w + 38.0 } else { 30.0 };
                let mid_w = (inner_w - 88.0 - 12.0 - right_edge_w).max(200.0);

                ui.horizontal_top(|ui| {
                    // Left: 88×88 rounded thumbnail
                    ui.allocate_ui_with_layout(
                        vec2(88.0, 94.6),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.add_space(3.3);
                            let (th_rect, _) =
                                ui.allocate_exact_size(vec2(88.0, 88.0), Sense::hover());
                            let thumb = if state.settings.performance_mode {
                                ""
                            } else {
                                snapshot.thumbnail_url.as_str()
                            };
                            draw_thumbnail(ui, th_rect, thumb, 10, &p);
                        },
                    );
                    ui.add_space(6.0);

                    // Middle column
                    ui.allocate_ui_with_layout(
                        vec2(mid_w, 94.6),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_max_width(mid_w);
                            ui.set_max_height(94.6);
                            ui.spacing_mut().item_spacing = vec2(6.0, 5.0);

                            // Top row: title or live download progress bar + YouTube pill + spinner
                            ui.horizontal(|ui| {
                                let disp_title = if snapshot.title.is_empty() {
                                    snapshot.url.clone()
                                } else {
                                    snapshot.title.clone()
                                };
                                let box_w = (mid_w - 86.0).clamp(150.0, 290.0);
                                let box_h = (ui.spacing().interact_size.y
                                    + ui.spacing().button_padding.y * 2.0)
                                    .max(28.0);
                                if let Some(ref vm) = active_vm {
                                    let cr = ui.visuals().widgets.inactive.corner_radius;
                                    let (box_rect, box_resp) = ui.allocate_exact_size(
                                        vec2(box_w, box_h),
                                        Sense::hover(),
                                    );
                                    ui.painter().rect_filled(
                                        box_rect,
                                        cr,
                                        ui.visuals().widgets.inactive.bg_fill,
                                    );
                                    ui.painter().rect_stroke(
                                        box_rect,
                                        cr,
                                        Stroke::new(1.0, p.border),
                                        StrokeKind::Inside,
                                    );
                                    paint_yt_progress(
                                        ui,
                                        box_rect,
                                        card_id,
                                        vm,
                                        &p,
                                        &mut want_toggle_pause,
                                        &mut want_cancel_dl,
                                    );
                                    box_resp.on_hover_text(disp_title.as_str());
                                } else {
                                    let tf = FontId::new(
                                        13.5,
                                        tokens::typography::semibold_family(),
                                    );
                                    let shaped_title = crate::rtl::truncate(&disp_title, |s| {
                                        ui.painter()
                                            .layout_no_wrap(s.to_owned(), tf.clone(), p.text)
                                            .size()
                                            .x
                                            <= box_w
                                    });
                                    let lbl_resp = ui.add_sized(
                                        vec2(box_w, box_h),
                                        egui::Label::new(
                                            egui::RichText::new(shaped_title)
                                                .size(13.5)
                                                .strong()
                                                .color(p.text),
                                        )
                                        .selectable(false),
                                    );
                                    if disp_title.len() > 24 {
                                        lbl_resp.on_hover_text(crate::rtl::visual(&disp_title));
                                    }
                                }

                                let yt_red = Color32::from_rgb(239, 83, 80);
                                let yt_bg = mk::blend(p.bg_card, yt_red, 0.16);
                                let (pr, _) =
                                    ui.allocate_exact_size(vec2(52.0, 18.0), Sense::hover());
                                ui.painter().rect_filled(pr, CornerRadius::same(99), yt_bg);
                                ui.painter().text(
                                    pr.center(),
                                    Align2::CENTER_CENTER,
                                    "YouTube",
                                    FontId::new(10.0, tokens::typography::semibold_family()),
                                    yt_red,
                                );

                                if snapshot.loading || snapshot.starting {
                                    let (rr, _) =
                                        ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                                    let t = ui.input(|i| i.time) as f32;
                                    let rot = t * 3.4;
                                    let sweep = 0.75 + 1.85 * (0.5 + 0.5 * (t * 2.4).sin());
                                    let mut pts = Vec::with_capacity(18);
                                    for i in 0..=17 {
                                        let a = rot + sweep * (i as f32 / 17.0);
                                        pts.push(pos2(
                                            rr.center().x + 6.0 * a.cos(),
                                            rr.center().y + 6.0 * a.sin(),
                                        ));
                                    }
                                    ui.painter().add(egui::Shape::line(
                                        pts,
                                        Stroke::new(2.0, p.accent_strong),
                                    ));
                                    ui.ctx().request_repaint();
                                }
                            });

                            // Stats row: uploader + duration + error
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
                                if !snapshot.uploader.is_empty() {
                                    let (ir, _) =
                                        ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                                    mi::paint_centered(
                                        ui.painter(),
                                        ir.center(),
                                        "person",
                                        13.0,
                                        p.text_muted,
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(crate::rtl::visual(
                                                &snapshot.uploader,
                                            ))
                                            .size(11.5)
                                            .color(p.text_muted),
                                        )
                                        .selectable(false),
                                    );
                                }
                                if snapshot.duration > 0 {
                                    let (ir, _) =
                                        ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                                    mi::paint_centered(
                                        ui.painter(),
                                        ir.center(),
                                        "schedule",
                                        13.0,
                                        p.accent_strong,
                                    );
                                    ui.label(
                                        egui::RichText::new(fmt_duration(snapshot.duration))
                                            .size(11.5)
                                            .color(p.text_muted),
                                    );
                                }
                                if let Some(ref err) = snapshot.error {
                                    ui.label(
                                        egui::RichText::new("Scan failed")
                                            .size(11.5)
                                            .color(p.status_error),
                                    )
                                    .on_hover_text(err);
                                } else if snapshot.loading {
                                    ui.label(
                                        egui::RichText::new("Scanning formats…")
                                            .size(11.5)
                                            .color(p.text_muted),
                                    );
                                }
                            });

                            // Action row: Cookie browser pill + Format ComboBox + Download + Open Folder
                            // All 4 controls share an exact 26px height and pinned horizontal positions.
                            ui.horizontal(|ui| {
                                let row_h = 26.0;
                                ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                                ui.spacing_mut().interact_size.y = row_h;
                                ui.spacing_mut().button_padding = vec2(8.0, 4.0);

                                let br_lbl = if snapshot.browser == "chrome" {
                                    "Chrome"
                                } else {
                                    "Firefox"
                                };
                                let br_btn = egui::Button::new(
                                    egui::RichText::new(br_lbl).size(12.0).color(p.text),
                                )
                                .min_size(vec2(62.0, row_h))
                                .fill(p.bg_surface)
                                .stroke(Stroke::new(1.0, p.border))
                                .corner_radius(CornerRadius::same(7));
                                if ui
                                    .add(br_btn)
                                    .on_hover_text("Click to switch cookie browser (Firefox / Chrome)")
                                    .clicked()
                                {
                                    want_toggle_browser = true;
                                }

                                let visible = snapshot.visible_formats();
                                let cur_label = snapshot
                                    .formats
                                    .get(snapshot.selected_format_idx)
                                    .map(|f| f.label.clone())
                                    .unwrap_or_else(|| "Best quality".to_owned());
                                let fmt_w = (mid_w - 62.0 - 6.0 - 26.0 - 6.0 - 26.0 - 6.0)
                                    .clamp(110.0, 210.0);
                                ui.allocate_ui_with_layout(
                                    vec2(fmt_w, row_h),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        egui::ComboBox::from_id_salt(("yt-fmt", card_id))
                                            .selected_text(
                                                egui::RichText::new(cur_label)
                                                    .size(12.0)
                                                    .color(p.text),
                                            )
                                            .width(fmt_w)
                                            .show_ui(ui, |ui| {
                                                for (idx, fmt) in visible {
                                                    let sz = fmt
                                                        .filesize
                                                        .map(|b| format!(" · {}", fmt_bytes(b)))
                                                        .unwrap_or_default();
                                                    let row_txt = format!("{}{}", fmt.label, sz);
                                                    if ui
                                                        .selectable_label(
                                                            idx == snapshot.selected_format_idx,
                                                            row_txt,
                                                        )
                                                        .clicked()
                                                    {
                                                        new_format_idx = Some(idx);
                                                    }
                                                }
                                            });
                                    },
                                );

                                let busy = active_vm.is_some() || snapshot.starting;
                                let (dl_r, dl_resp) =
                                    ui.allocate_exact_size(vec2(26.0, row_h), Sense::click());
                                let dl_bg = if busy {
                                    mk::blend(p.bg_card, p.accent, 0.08)
                                } else if dl_resp.hovered() {
                                    p.accent_strong
                                } else {
                                    p.accent
                                };
                                ui.painter().rect_filled(dl_r, CornerRadius::same(7), dl_bg);
                                mi::paint_centered(
                                    ui.painter(),
                                    dl_r.center(),
                                    if busy { "hourglass_top" } else { "download" },
                                    15.0,
                                    Color32::WHITE,
                                );
                                if dl_resp.clicked() && !busy {
                                    want_download = true;
                                }
                                dl_resp.on_hover_text("Download selected format");

                                if let Some(first_ok) =
                                    snapshot.history.iter().find(|h| h.ok && !h.path.is_empty())
                                {
                                    let (fr, fresp) =
                                        ui.allocate_exact_size(vec2(26.0, row_h), Sense::click());
                                    let fbg = if fresp.hovered() {
                                        mk::blend(p.bg_card, p.accent, 0.20)
                                    } else {
                                        p.bg_surface
                                    };
                                    ui.painter().rect_filled(fr, CornerRadius::same(7), fbg);
                                    ui.painter().rect_stroke(
                                        fr,
                                        CornerRadius::same(7),
                                        Stroke::new(1.0, p.border),
                                        StrokeKind::Inside,
                                    );
                                    mi::paint_centered(
                                        ui.painter(),
                                        fr.center(),
                                        "folder_open",
                                        14.0,
                                        p.text,
                                    );
                                    if fresp.clicked() {
                                        open_folder_path = Some(first_ok.path.clone());
                                    }
                                    fresp.on_hover_text("Open download folder");
                                }
                            });
                        },
                    );

                    // Right edge: Remove (×), Re-scan (↻), and pinned history list
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                        ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
                        ui.allocate_ui_with_layout(
                            vec2(26.0, 94.6),
                            egui::Layout::top_down(egui::Align::Center),
                            |ui| {
                                if icon_well(ui, "close", "Remove YouTube card", p.status_error, &p)
                                {
                                    want_remove = true;
                                }
                                ui.add_space(8.3);
                                if icon_well(
                                    ui,
                                    "checklist",
                                    "Select formats to download",
                                    p.accent_strong,
                                    &p,
                                ) {
                                    want_open_batch = true;
                                }
                                ui.add_space(8.3);
                                if icon_well(ui, "refresh", "Re-scan formats", p.text, &p) {
                                    want_refresh = true;
                                }
                            },
                        );

                        if show_hist_side {
                            ui.add_space(8.0);
                            let hist_resp = ui
                                .allocate_ui_with_layout(
                                    vec2(hist_w, 94.6),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| {
                                        ui.set_min_width(hist_w);
                                        ui.set_max_width(hist_w);
                                        ui.set_max_height(94.6);
                                        if !snapshot.history.is_empty() {
                                            let hist_key = egui::Id::unique(("yt-hist-as", card_id));
                                            let mut sa = ScrollArea::vertical()
                                                .id_salt(("yt-hist", card_id))
                                                .max_height(92.0)
                                                .auto_shrink([false, true]);
                                            if let Some(y) = crate::github_ui::take_hist_autoscroll_y(ui.ctx(), hist_key) {
                                                sa = sa.vertical_scroll_offset(y);
                                            }
                                            let sa_out = sa
                                                .show(ui, |ui| {
                                                    ui.spacing_mut().item_spacing =
                                                        vec2(4.0, 3.0);
                                                    for (hidx, item) in
                                                        snapshot.history.iter().enumerate()
                                                    {
                                                        let row_w = ui.available_width();
                                                        let (row_r, row_resp) =
                                                            ui.allocate_exact_size(
                                                                vec2(row_w, 22.0),
                                                                Sense::click(),
                                                            );
                                                        let hov_t = ui.ctx().animate_bool_with_time(
                                                            egui::Id::unique((
                                                                "yt-hrow", card_id, hidx,
                                                            )),
                                                            row_resp.hovered(),
                                                            0.14,
                                                        );
                                                        if hov_t > 0.01 {
                                                            ui.painter().rect_filled(
                                                                row_r,
                                                                CornerRadius::same(6),
                                                                mk::blend(
                                                                    p.bg_card,
                                                                    p.accent,
                                                                    0.14 * hov_t,
                                                                ),
                                                            );
                                                        }
                                                        let tag_r = Rect::from_min_size(
                                                            pos2(
                                                                row_r.min.x + 4.0,
                                                                row_r.center().y - 7.5,
                                                            ),
                                                            vec2(26.0, 15.0),
                                                        );
                                                        ui.painter().rect_filled(
                                                            tag_r,
                                                            CornerRadius::same(99),
                                                            mk::blend(
                                                                p.bg_card,
                                                                p.status_complete,
                                                                0.14,
                                                            ),
                                                        );
                                                        ui.painter().text(
                                                            tag_r.center(),
                                                            Align2::CENTER_CENTER,
                                                            "VID",
                                                            FontId::new(
                                                                9.0,
                                                                tokens::typography::semibold_family(
                                                                ),
                                                            ),
                                                            p.status_complete,
                                                        );
                                                        let name_x = tag_r.max.x + 6.0;
                                                        let name_clip = Rect::from_min_max(
                                                            pos2(name_x, row_r.min.y),
                                                            pos2(row_r.max.x - 4.0, row_r.max.y),
                                                        );
                                                        ui.painter()
                                                            .with_clip_rect(name_clip)
                                                            .text(
                                                                pos2(name_x, row_r.center().y),
                                                                Align2::LEFT_CENTER,
                                                                crate::rtl::visual(&item.filename),
                                                                FontId::proportional(10.5),
                                                                if hov_t > 0.3 {
                                                                    p.text
                                                                } else {
                                                                    p.text_muted
                                                                },
                                                            );
                                                        if row_resp.double_clicked()
                                                            && item.ok
                                                            && !item.path.is_empty()
                                                        {
                                                            open_folder_path =
                                                                Some(item.path.clone());
                                                        }
                                                        crate::github_ui::history_hover_tooltip(
                                                            ui,
                                                            row_resp,
                                                            ("yt-hist-hov", card_id, hidx),
                                                            &item.filename,
                                                            item.ok && !item.path.is_empty(),
                                                        );
                                                    }
                                                });
                                            let _ = crate::github_ui::apply_hist_autoscroll(
                                                ui.ctx(),
                                                hist_key,
                                                sa_out.state,
                                                sa_out.content_size.y,
                                                sa_out.inner_rect.height(),
                                                sa_out.inner_rect,
                                            );
                                        }
                                    },
                                )
                                .response;
                            if !snapshot.history.is_empty()
                                && ui.rect_contains_pointer(hist_resp.rect)
                            {
                                ui.ctx().input_mut(|i| {
                                    i.smooth_scroll_delta = egui::Vec2::ZERO;
                                });
                            }
                        }
                    });
                });
            });
    });

    ui.data_mut(|d| d.insert_temp(rect_id, slot_rect));
    if let Some(ref br) = bg_resp {
        crate::github_ui::gh_card_ripple(ui, card_id, card_rect, br, p.accent);
    }
    } // end if !state.view_compact

    if let Some(idx) = new_format_idx {
        if let Some(card) = state.youtube_cards.iter_mut().find(|c| c.id == card_id) {
            card.selected_format_idx = idx;
        }
        save_all(&state.youtube_cards);
    }
    if want_toggle_browser {
        if let Some(card) = state.youtube_cards.iter_mut().find(|c| c.id == card_id) {
            card.browser = if card.browser == "chrome" {
                "firefox".to_owned()
            } else {
                "chrome".to_owned()
            };
        }
        save_all(&state.youtube_cards);
        trigger_scan(state, ctx, card_id);
    }
    if want_refresh {
        trigger_scan(state, ctx, card_id);
    }
    if want_download {
        start_download(state, ctx, card_id);
    }
    if want_toggle_pause {
        if let Some(ref vm) = active_vm {
            let gid = vm.gid.clone();
            let is_paused = vm.status == crate::state::Status::Paused;
            if is_paused {
                let cid = card_id.to_owned();
                ctx.emit("yt-card-dl-started", move |app| async move {
                    match moonhunt_core::ytdlp::resume_yt_download(app, gid).await {
                        Ok(new_gid) => Ok(serde_json::json!({ "id": cid, "ok": true, "gid": new_gid })),
                        Err(err) => Ok(serde_json::json!({ "id": cid, "ok": false, "error": err })),
                    }
                });
            } else {
                ctx.run(move |app| async move {
                    let _ = moonhunt_core::ytdlp::pause_yt_download(app, gid);
                    Ok(String::new())
                });
            }
        }
    }
    if want_cancel_dl {
        if let Some(ref vm) = active_vm {
            let gid = vm.gid.clone();
            if let Some(card) = state.youtube_cards.iter_mut().find(|c| c.id == card_id) {
                card.active_gid = None;
            }
            save_all(&state.youtube_cards);
            ctx.run(move |app| async move {
                let _ = moonhunt_core::ytdlp::cancel_yt_download(app, gid);
                Ok(String::new())
            });
        }
    }
    if let Some(fp) = open_folder_path {
        if let Some(parent) = Path::new(&fp).parent() {
            let _ = moonhunt_core::util::open_path(parent);
        }
    }
    if want_open_batch {
        state.yt_batch_modal_id = Some(card_id.to_owned());
        state.yt_batch_checked.clear();
        if !snapshot.loading && snapshot.formats.is_empty() {
            trigger_scan(state, ctx, card_id);
        }
    }
    if want_remove {
        state.youtube_cards.retain(|c| c.id != card_id);
        if state.yt_batch_modal_id.as_deref() == Some(card_id) {
            state.yt_batch_modal_id = None;
        }
        save_all(&state.youtube_cards);
    }
}

fn paint_yt_progress(
    ui: &mut Ui,
    rect: Rect,
    card_id: &str,
    vm: &crate::state::DownloadVm,
    p: &tokens::Palette,
    want_toggle_pause: &mut bool,
    want_cancel: &mut bool,
) {
    let inner = rect.shrink(1.0);
    if inner.width() <= 4.0 || inner.height() <= 4.0 {
        return;
    }
    let paused = vm.status == crate::state::Status::Paused;
    let col = if paused {
        Color32::from_rgb(0xd6, 0x8e, 0x26)
    } else {
        p.accent
    };
    let fill_col = Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 68);
    let bar_col = Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 210);
    let cr = CornerRadius::same(5);
    if vm.total > 0 {
        let frac = (vm.progress / 100.0).clamp(0.0, 1.0);
        let fw = inner.width() * frac;
        if fw > 1.0 {
            let fill_cr = if frac < 0.98 {
                CornerRadius { nw: cr.nw, sw: cr.sw, ne: 2, se: 2 }
            } else {
                cr
            };
            let fill_r = Rect::from_min_size(inner.min, vec2(fw, inner.height()));
            ui.painter().rect_filled(fill_r, fill_cr, fill_col);
            let inset_l = 3.0;
            let inset_r = if fill_cr.se > 0 { 1.5 } else { 0.0 };
            let lw = fw - inset_l - inset_r;
            if lw > 1.0 {
                let line_r = Rect::from_min_size(
                    pos2(inner.min.x + inset_l, inner.max.y - 2.0),
                    vec2(lw, 2.0),
                );
                ui.painter()
                    .with_clip_rect(inner)
                    .rect_filled(line_r, CornerRadius::same(1), bar_col);
            }
        }
    } else {
        let t = if paused {
            0.34
        } else {
            ui.ctx().request_repaint();
            (ui.input(|i| i.time) as f32 * 0.85) % 1.0
        };
        let seg_w = (inner.width() * 0.32).max(20.0);
        let x0 = inner.min.x + (inner.width() - seg_w) * t;
        let fill_r = Rect::from_min_size(pos2(x0, inner.min.y), vec2(seg_w, inner.height()));
        ui.painter()
            .with_clip_rect(inner)
            .rect_filled(fill_r, cr, fill_col);
    }

    let mut parts = Vec::new();
    if paused {
        parts.push("Paused".to_owned());
    }
    if vm.total > 0 {
        parts.push(format!("{:.0}%", vm.progress.clamp(0.0, 100.0)));
        parts.push(format!(
            "{} / {}",
            fmt_bytes(vm.completed.min(vm.total)),
            fmt_bytes(vm.total)
        ));
    } else if vm.completed > 0 {
        parts.push(fmt_bytes(vm.completed));
    } else if !paused {
        parts.push("Starting…".to_owned());
    }
    if !paused && vm.speed > 0 {
        parts.push(format!("{}/s", fmt_bytes(vm.speed)));
    }
    let text = parts.join(" · ");
    let text_r = inner.shrink2(vec2(8.0, 0.0));
    let galley = ui
        .painter()
        .layout_no_wrap(text, FontId::proportional(11.5), p.text);
    let pos = pos2(
        text_r.center().x - galley.size().x.min(text_r.width()) / 2.0,
        text_r.center().y - galley.size().y / 2.0,
    );
    ui.painter().with_clip_rect(text_r).galley(pos, galley, p.text);

    let hovered = ui.rect_contains_pointer(inner);
    let veil_t = ui.ctx().animate_bool_with_time(
        egui::Id::unique(("yt-prog-hov", card_id)),
        hovered,
        0.12,
    );
    if veil_t > 0.01 {
        ui.painter().rect_filled(
            inner,
            cr,
            Color32::from_rgba_unmultiplied(15, 17, 24, (195.0 * veil_t) as u8),
        );
    }
    if hovered {
        let btn_sz = 18.0;
        let gap = 8.0;
        let total_w = btn_sz * 2.0 + gap;
        let start_x = inner.center().x - total_w / 2.0;
        let top_y = inner.center().y - btn_sz / 2.0;
        let pause_r = Rect::from_min_size(pos2(start_x, top_y), vec2(btn_sz, btn_sz));
        let cancel_r = Rect::from_min_size(pos2(start_x + btn_sz + gap, top_y), vec2(btn_sz, btn_sz));

        let pause_resp = ui.interact(
            pause_r,
            egui::Id::unique(("yt-prog-pause", card_id)),
            Sense::click(),
        );
        let cancel_resp = ui.interact(
            cancel_r,
            egui::Id::unique(("yt-prog-cancel", card_id)),
            Sense::click(),
        );
        ui.painter().rect_filled(
            pause_r,
            CornerRadius::same(5),
            if pause_resp.hovered() {
                Color32::from_rgba_unmultiplied(p.accent.r(), p.accent.g(), p.accent.b(), 72)
            } else {
                Color32::from_white_alpha(26)
            },
        );
        mi::paint_centered(
            ui.painter(),
            pause_r.center(),
            if paused { "play_arrow" } else { "pause" },
            14.0,
            if pause_resp.hovered() {
                p.accent_strong
            } else {
                p.text
            },
        );
        ui.painter().rect_filled(
            cancel_r,
            CornerRadius::same(5),
            if cancel_resp.hovered() {
                Color32::from_rgba_unmultiplied(
                    p.status_error.r(),
                    p.status_error.g(),
                    p.status_error.b(),
                    85,
                )
            } else {
                Color32::from_white_alpha(26)
            },
        );
        mi::paint_centered(
            ui.painter(),
            cancel_r.center(),
            "close",
            14.0,
            if cancel_resp.hovered() {
                p.status_error
            } else {
                p.text
            },
        );
        if pause_resp.clicked() {
            *want_toggle_pause = true;
        }
        if cancel_resp.clicked() {
            *want_cancel = true;
        }
        pause_resp.on_hover_text(if paused { "Resume" } else { "Pause" });
        cancel_resp.on_hover_text("Cancel & remove file");
    }
}

fn icon_well(ui: &mut Ui, icon: &str, tip: &str, fg: Color32, p: &tokens::Palette) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(7),
            mk::blend(p.bg_card, fg, 0.14),
        );
    }
    mi::paint_centered(
        ui.painter(),
        rect.center(),
        icon,
        15.0,
        if resp.hovered() { fg } else { p.text_muted },
    );
    let clicked = resp.clicked();
    resp.on_hover_text(tip);
    clicked
}

fn format_badge_text(fmt: &YtCardFormat) -> Option<String> {
    if fmt.format_id == "bestaudio" {
        return Some("MP3".to_owned());
    }
    if fmt.format_id == "best" {
        return Some("BEST".to_owned());
    }
    if !fmt.has_video && fmt.has_audio {
        return Some("AUDIO".to_owned());
    }
    let r = fmt.resolution.trim();
    if r.is_empty() || r == "audio only" {
        return None;
    }
    if let Some((_, h)) = r.split_once('x') {
        let clean_h = h.trim_end_matches('p');
        if !clean_h.is_empty() {
            return Some(format!("{clean_h}p"));
        }
    }
    Some(r.to_owned())
}

pub fn show_batch_download_modal(state: &mut UiState, ctx: &egui::Context, cctx: &Ctx) {
    let Some(card_id) = state.yt_batch_modal_id.clone() else {
        return;
    };
    let Some(snapshot) = state.youtube_cards.iter().find(|c| c.id == card_id).cloned() else {
        state.yt_batch_modal_id = None;
        return;
    };

    let p = mk::pal();
    let screen = ctx.content_rect();
    let mut want_close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut want_download = false;

    let mw = (screen.width() - 80.0).clamp(440.0, 560.0);
    let mh = (screen.height() - 80.0).clamp(340.0, 520.0);

    let visible: Vec<(usize, YtCardFormat)> = snapshot
        .visible_formats()
        .into_iter()
        .map(|(i, f)| (i, f.clone()))
        .collect();
    let selected_count = visible
        .iter()
        .filter(|(i, _)| state.yt_batch_checked.contains(&i.to_string()))
        .count();
    let disp_title = if snapshot.title.is_empty() {
        snapshot.url.clone()
    } else {
        snapshot.title.clone()
    };

    let modal_rect = Rect::from_center_size(screen.center(), vec2(mw, mh));

    egui::Area::new(egui::Id::unique("yt-batch-modal"))
        .fixed_pos(screen.min)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            let resp = ui.allocate_response(screen.size(), Sense::click());
            ui.painter()
                .rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(155));
            if resp.clicked()
                && ui
                    .ctx()
                    .pointer_interact_pos()
                    .is_some_and(|q| !modal_rect.contains(q))
            {
                want_close = true;
            }
            ui.scope_builder(egui::UiBuilder::new().max_rect(modal_rect), |ui| {
                Frame::new()
                    .fill(p.bg_surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::same(18))
                    .shadow(egui::Shadow {
                        offset: [0, 14],
                        blur: 32,
                        spread: 0,
                        color: Color32::from_black_alpha(150),
                    })
                    .show(ui, |ui| {
                        ui.set_width(mw - 36.0);
                        ui.set_height(mh - 36.0);

                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
                        ui.painter().rect_filled(
                            ir,
                            CornerRadius::same(8),
                            mk::blend(p.bg_card, p.accent, 0.16),
                        );
                        mi::paint_centered(
                            ui.painter(),
                            ir.center(),
                            "checklist",
                            17.0,
                            p.accent_strong,
                        );
                        ui.add_space(6.0);
                        let title_max_w = (mw - 120.0).max(160.0);
                        let hdr_tf =
                            FontId::new(14.5, tokens::typography::semibold_family());
                        let trunc_hdr = crate::rtl::truncate(&disp_title, |s| {
                            ui.painter()
                                .layout_no_wrap(s.to_owned(), hdr_tf.clone(), p.text)
                                .size()
                                .x
                                <= title_max_w
                        });
                        ui.vertical(|ui| {
                            ui.set_max_width(title_max_w);
                            ui.spacing_mut().item_spacing = vec2(4.0, 1.0);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(trunc_hdr)
                                        .size(14.5)
                                        .strong()
                                        .color(p.text),
                                )
                                .selectable(false),
                            );
                            ui.label(
                                egui::RichText::new("Select formats & qualities to download")
                                    .size(11.5)
                                    .color(p.text_muted),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_well(ui, "close", "Close", p.text_muted, &p) {
                                want_close = true;
                            }
                        });
                    });

                    ui.add_space(10.0);

                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !visible.is_empty(),
                                egui::Button::new(egui::RichText::new("Select All").size(11.5))
                                    .fill(p.bg_card)
                                    .stroke(Stroke::new(1.0, p.border))
                                    .corner_radius(CornerRadius::same(7)),
                            )
                            .clicked()
                        {
                            for (i, _) in &visible {
                                state.yt_batch_checked.insert(i.to_string());
                            }
                        }
                        if ui
                            .add_enabled(
                                selected_count > 0,
                                egui::Button::new(egui::RichText::new("Clear").size(11.5))
                                    .fill(p.bg_card)
                                    .stroke(Stroke::new(1.0, p.border))
                                    .corner_radius(CornerRadius::same(7)),
                            )
                            .clicked()
                        {
                            state.yt_batch_checked.clear();
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let pill_col = if selected_count > 0 {
                                p.accent_strong
                            } else {
                                p.text_muted
                            };
                            let (pr, _) =
                                ui.allocate_exact_size(vec2(74.0, 20.0), Sense::hover());
                            ui.painter().rect_filled(
                                pr,
                                CornerRadius::same(99),
                                mk::blend(
                                    p.bg_card,
                                    p.accent,
                                    if selected_count > 0 { 0.14 } else { 0.04 },
                                ),
                            );
                            ui.painter().text(
                                pr.center(),
                                Align2::CENTER_CENTER,
                                format!("{selected_count} selected"),
                                FontId::new(10.5, tokens::typography::semibold_family()),
                                pill_col,
                            );
                        });
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    let body_h = (mh - 180.0).max(120.0);
                    ScrollArea::vertical()
                        .id_salt(("yt-batch-scroll", &snapshot.id))
                        .max_height(body_h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            if visible.is_empty() {
                                ui.centered_and_justified(|ui| {
                                    ui.label(
                                        egui::RichText::new(if snapshot.loading {
                                            "Scanning available formats..."
                                        } else {
                                            "No formats scanned yet."
                                        })
                                        .size(12.5)
                                        .color(p.text_muted),
                                    );
                                });
                            } else {
                                let groups: [(&str, &str, Vec<(usize, &YtCardFormat)>); 4] = [
                                    (
                                        "auto_awesome",
                                        "Recommended & Merged",
                                        visible
                                            .iter()
                                            .filter(|(_, f)| {
                                                f.format_id == "best"
                                                    || f.format_id == "bestaudio"
                                                    || f.format_id.starts_with("merge:")
                                            })
                                            .map(|(i, f)| (*i, f))
                                            .collect(),
                                    ),
                                    (
                                        "movie",
                                        "Video + Audio",
                                        visible
                                            .iter()
                                            .filter(|(_, f)| {
                                                f.has_video
                                                    && f.has_audio
                                                    && f.format_id != "best"
                                                    && !f.format_id.starts_with("merge:")
                                            })
                                            .map(|(i, f)| (*i, f))
                                            .collect(),
                                    ),
                                    (
                                        "videocam",
                                        "Video Only",
                                        visible
                                            .iter()
                                            .filter(|(_, f)| f.has_video && !f.has_audio)
                                            .map(|(i, f)| (*i, f))
                                            .collect(),
                                    ),
                                    (
                                        "music_note",
                                        "Audio Only",
                                        visible
                                            .iter()
                                            .filter(|(_, f)| {
                                                !f.has_video
                                                    && f.has_audio
                                                    && f.format_id != "bestaudio"
                                            })
                                            .map(|(i, f)| (*i, f))
                                            .collect(),
                                    ),
                                ];

                                for (sec_icon, sec_title, rows) in groups {
                                    if rows.is_empty() {
                                        continue;
                                    }
                                    Frame::new()
                                        .fill(mk::blend(p.bg_card, p.bg_surface, 0.45))
                                        .stroke(Stroke::new(1.0, p.border))
                                        .corner_radius(CornerRadius::same(10))
                                        .inner_margin(Margin::same(12))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
                                            ui.horizontal(|ui| {
                                                let (ir, _) = ui.allocate_exact_size(
                                                    vec2(16.0, 16.0),
                                                    Sense::hover(),
                                                );
                                                mi::paint_centered(
                                                    ui.painter(),
                                                    ir.center(),
                                                    sec_icon,
                                                    15.0,
                                                    p.accent_strong,
                                                );
                                                ui.label(
                                                    egui::RichText::new(sec_title)
                                                        .size(12.5)
                                                        .strong()
                                                        .color(p.text),
                                                );
                                            });

                                            for (idx, fmt) in rows {
                                                let key = idx.to_string();
                                                let checked = state.yt_batch_checked.contains(&key);
                                                let row_w = ui.available_width();
                                                let (row_r, row_resp) = ui.allocate_exact_size(
                                                    vec2(row_w, 24.0),
                                                    Sense::click(),
                                                );
                                                if row_resp.hovered() {
                                                    ui.painter().rect_filled(
                                                        row_r,
                                                        CornerRadius::same(6),
                                                        mk::blend(p.bg_card, p.accent, 0.08),
                                                    );
                                                }
                                                // Pinned right-side columns:
                                                // [Quality Badge (54px)] [gap 8px] [File Size (66px)]
                                                let size_w = 66.0;
                                                let badge_w = 54.0;
                                                let size_r = Rect::from_min_size(
                                                    pos2(
                                                        row_r.max.x - size_w - 4.0,
                                                        row_r.min.y,
                                                    ),
                                                    vec2(size_w, row_r.height()),
                                                );
                                                let badge_r = Rect::from_min_size(
                                                    pos2(
                                                        size_r.min.x - 8.0 - badge_w,
                                                        row_r.center().y - 8.5,
                                                    ),
                                                    vec2(badge_w, 17.0),
                                                );
                                                let cb_r = Rect::from_min_size(
                                                    pos2(row_r.min.x + 4.0, row_r.center().y - 8.0),
                                                    vec2(16.0, 16.0),
                                                );
                                                // Paint checkbox inside cb_r
                                                {
                                                    let cr = CornerRadius::same(4);
                                                    if checked {
                                                        let fill = if row_resp.hovered() {
                                                            mk::blend(p.accent, Color32::WHITE, 0.14)
                                                        } else {
                                                            p.accent
                                                        };
                                                        ui.painter().rect_filled(cb_r, cr, fill);
                                                        let c = cb_r.center();
                                                        ui.painter().line_segment(
                                                            [
                                                                pos2(c.x - 4.0, c.y + 0.2),
                                                                pos2(c.x - 1.2, c.y + 3.2),
                                                            ],
                                                            Stroke::new(1.9, Color32::WHITE),
                                                        );
                                                        ui.painter().line_segment(
                                                            [
                                                                pos2(c.x - 1.2, c.y + 3.2),
                                                                pos2(c.x + 4.2, c.y - 2.8),
                                                            ],
                                                            Stroke::new(1.9, Color32::WHITE),
                                                        );
                                                    } else {
                                                        let fill = if row_resp.hovered() {
                                                            mk::blend(p.bg_card, p.accent, 0.08)
                                                        } else {
                                                            p.bg_card
                                                        };
                                                        let stroke_col = if row_resp.hovered() {
                                                            p.accent
                                                        } else {
                                                            p.border
                                                        };
                                                        ui.painter().rect_filled(cb_r, cr, fill);
                                                        ui.painter().rect_stroke(
                                                            cb_r,
                                                            cr,
                                                            Stroke::new(1.1, stroke_col),
                                                            StrokeKind::Inside,
                                                        );
                                                    }
                                                }
                                                let lbl_x = cb_r.max.x + 8.0;
                                                let lbl_clip = Rect::from_min_max(
                                                    pos2(lbl_x, row_r.min.y),
                                                    pos2((badge_r.min.x - 8.0).max(lbl_x + 20.0), row_r.max.y),
                                                );
                                                ui.painter()
                                                    .with_clip_rect(lbl_clip)
                                                    .text(
                                                        pos2(lbl_x, row_r.center().y),
                                                        Align2::LEFT_CENTER,
                                                        &fmt.label,
                                                        FontId::proportional(12.0),
                                                        p.text,
                                                    );
                                                // Pinned quality badge
                                                if let Some(badge) = format_badge_text(fmt) {
                                                    ui.painter().rect_filled(
                                                        badge_r,
                                                        CornerRadius::same(5),
                                                        mk::blend(p.bg_card, p.accent, 0.14),
                                                    );
                                                    ui.painter().rect_stroke(
                                                        badge_r,
                                                        CornerRadius::same(5),
                                                        Stroke::new(
                                                            1.0,
                                                            mk::blend(p.border, p.accent, 0.28),
                                                        ),
                                                        StrokeKind::Inside,
                                                    );
                                                    ui.painter().text(
                                                        badge_r.center(),
                                                        Align2::CENTER_CENTER,
                                                        badge,
                                                        FontId::new(
                                                            10.0,
                                                            tokens::typography::semibold_family(),
                                                        ),
                                                        p.accent_strong,
                                                    );
                                                }
                                                // Pinned file size column
                                                let (sz_txt, sz_col) = match fmt.filesize {
                                                    Some(sz) if sz > 0 => {
                                                        (fmt_bytes(sz), p.text_muted)
                                                    }
                                                    _ => ("—".to_owned(), p.text_dim),
                                                };
                                                ui.painter().text(
                                                    pos2(size_r.max.x, size_r.center().y),
                                                    Align2::RIGHT_CENTER,
                                                    sz_txt,
                                                    FontId::proportional(11.0),
                                                    sz_col,
                                                );
                                                if row_resp.clicked() {
                                                    if checked {
                                                        state.yt_batch_checked.remove(&key);
                                                    } else {
                                                        state.yt_batch_checked.insert(key);
                                                    }
                                                }
                                            }
                                        });
                                }
                            }
                        });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        let hint = if selected_count > 1 {
                            "Queued separately in a group named after this video".to_owned()
                        } else if selected_count == 1 {
                            "Downloads directly on the YouTube card".to_owned()
                        } else {
                            "Check one or more formats to download".to_owned()
                        };
                        ui.label(egui::RichText::new(hint).size(11.0).color(p.text_muted));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let dl_btn = egui::Button::new(
                                egui::RichText::new("Download")
                                    .size(12.5)
                                    .strong()
                                    .color(if selected_count > 0 {
                                        Color32::WHITE
                                    } else {
                                        p.text_muted
                                    }),
                            )
                            .min_size(vec2(92.0, 30.0))
                            .fill(if selected_count > 0 {
                                p.accent
                            } else {
                                p.bg_card
                            })
                            .stroke(Stroke::new(
                                1.0,
                                if selected_count > 0 { p.accent } else { p.border },
                            ))
                            .corner_radius(CornerRadius::same(8));
                            if ui.add_enabled(selected_count > 0, dl_btn).clicked() {
                                want_download = true;
                            }
                            if ui
                                .add(
                                    egui::Button::new(egui::RichText::new("Cancel").size(12.5))
                                        .min_size(vec2(74.0, 30.0))
                                        .fill(p.bg_card)
                                        .stroke(Stroke::new(1.0, p.border))
                                        .corner_radius(CornerRadius::same(8)),
                                )
                                .clicked()
                            {
                                want_close = true;
                            }
                        });
                    });
                });
            });
        });

    if want_download {
        let picked: Vec<(usize, YtCardFormat)> = visible
            .into_iter()
            .filter(|(i, _)| state.yt_batch_checked.contains(&i.to_string()))
            .collect();
        if picked.len() == 1 {
            let (idx, _) = picked.into_iter().next().unwrap();
            if let Some(card) = state.youtube_cards.iter_mut().find(|c| c.id == card_id) {
                card.selected_format_idx = idx;
            }
            start_download(state, cctx, &card_id);
        } else if picked.len() > 1 {
            let group_name = disp_title;
            let group_id = state
                .groups
                .iter()
                .find(|g| g.name == group_name)
                .map(|g| g.id.clone())
                .unwrap_or_else(|| state.group_create(&group_name, "#ef5350", Vec::new()));
            let save_dir = if snapshot.save_dir.trim().is_empty() {
                None
            } else {
                Some(snapshot.save_dir.clone())
            };
            let count = picked.len();
            for (_, fmt) in picked {
                let is_audio_only = !fmt.has_video && fmt.has_audio;
                let format_str = if is_audio_only {
                    "mp3".to_owned()
                } else {
                    "mp4".to_owned()
                };
                let quality = if fmt.resolution.is_empty() {
                    None
                } else {
                    Some(fmt.resolution)
                };
                let url = snapshot.url.clone();
                let browser = snapshot.browser.clone();
                let dir = save_dir.clone();
                let group = group_id.clone();
                cctx.emit("grp-pending-add", move |app| async move {
                    let gid = moonhunt_core::ytdlp::add_yt_download(
                        app,
                        url,
                        format_str,
                        quality,
                        dir,
                        Some(browser),
                        Some(fmt.format_id),
                        Some(fmt.has_video),
                        Some(fmt.has_audio),
                    )
                    .await?;
                    Ok(serde_json::json!({ "group": group, "gid": gid }))
                });
            }
            state.toast(
                true,
                format!("Queued {count} formats in group \"{group_name}\""),
            );
        }
        want_close = true;
    }

    if want_close {
        state.yt_batch_modal_id = None;
        state.yt_batch_checked.clear();
    }
}
