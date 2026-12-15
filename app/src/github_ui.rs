//! GitHub Repository Cards & Mini Repo Modal.
//!
//! When a user adds a GitHub repository URL (e.g. `https://github.com/Lemxy/WinRust`),
//! it enters a static phase as a dedicated card in the Downloads list:
//! - Rounded owner avatar preview on the left
//! - Repo title, GitHub/Static badges, and Star / Fork / Watch counts
//! - Branch dropdown and Release version dropdown (+ asset selector when multiple)
//! - Download Source (ZIP) and Download Release buttons that download *inside*
//!   the card itself (up to 2 progress bars: Source & Release) without creating
//!   separate download cards
//! - Scrollable in-card history when multiple downloads have been completed
//! - Double-clicking the card opens a rounded Mini Repo modal showing Files,
//!   README, Contributors, Releases, About, and License.

use crate::screens::Ctx;
use crate::state::UiState;
use crate::ui::{icons as mi, tokens, widgets as mk};
use egui::{
    Align2, Color32, ColorImage, CornerRadius, FontId, Frame, Margin, Rect, ScrollArea, Sense,
    Stroke, StrokeKind, TextureHandle, Ui, pos2, vec2,
};
use moonhunt_core::github::{
    GitHubRepoDetails, GitHubRepoInfo, SavedGitHubHistoryItem, SavedGitHubRepo,
};
use moonhunt_core::util::format_bytes;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug)]
pub struct InCardDownload {
    pub downloaded: u64,
    pub total: u64,
    /// `0.0..=100.0`, or `< 0.0` when Content-Length is unknown (indeterminate).
    pub progress: f32,
    pub speed: u64,
    /// Size announced by the GitHub API (release asset size), used when the
    /// server sends no Content-Length. `0` when unknown (e.g. source zips).
    pub total_hint: u64,
    pub paused: bool,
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

/// `42% · 5.1 MB / 12.0 MB · 1.2 MB/s` (parts drop out when unknown).
fn progress_text(dl: &InCardDownload, with_speed: bool) -> String {
    let total = if dl.total > 0 { dl.total } else { dl.total_hint };
    let mut parts: Vec<String> = Vec::new();
    if dl.paused {
        parts.push("Paused".to_owned());
    }
    if total > 0 {
        let pct = (dl.downloaded as f64 / total as f64 * 100.0).clamp(0.0, 100.0);
        parts.push(format!("{pct:.0}%"));
        parts.push(format!("{} / {}", fmt_bytes(dl.downloaded.min(total)), fmt_bytes(total)));
    } else if dl.downloaded > 0 {
        parts.push(fmt_bytes(dl.downloaded));
    } else if !dl.paused {
        parts.push("Starting…".to_owned());
    }
    if with_speed && !dl.paused && dl.speed > 0 {
        parts.push(format!("{}/s", fmt_bytes(dl.speed)));
    }
    parts.join(" · ")
}

#[derive(Clone, Debug)]
pub struct GitHubHistoryItem {
    /// `"source"` or `"release"`
    pub kind: String,
    pub label: String,
    pub filename: String,
    pub path: String,
    pub size: u64,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct GitHubRepoCard {
    pub id: String,
    pub owner: String,
    pub repo: String,
    pub url: String,
    pub save_dir: String,
    pub loading: bool,
    pub error: Option<String>,
    pub info: Option<GitHubRepoInfo>,
    pub selected_branch: String,
    pub selected_release_idx: usize,
    pub selected_asset_idx: usize,
    pub added_at: u64,
    /// `false` = Source ZIP, `true` = Release
    pub download_release_mode: bool,
    /// Progress bar #1: Source ZIP download
    pub source_dl: Option<InCardDownload>,
    /// Progress bar #2: Release download
    pub release_dl: Option<InCardDownload>,
    /// Completed/failed downloads history (newest first)
    pub history: Vec<GitHubHistoryItem>,
    /// Lazy-loaded details for the Mini Repo modal
    pub details_loading: bool,
    pub details_branch: String,
    pub details: Option<GitHubRepoDetails>,
    pub details_error: Option<String>,
}

impl GitHubRepoCard {
    pub fn new(owner: String, repo: String, save_dir: String) -> Self {
        let id = format!("gh:{}/{}", owner.to_ascii_lowercase(), repo.to_ascii_lowercase());
        let url = format!("https://github.com/{owner}/{repo}");
        let added_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Self {
            id,
            owner,
            repo,
            url,
            save_dir,
            loading: true,
            error: None,
            info: None,
            selected_branch: "main".to_string(),
            selected_release_idx: 0,
            selected_asset_idx: 0,
            added_at,
            download_release_mode: false,
            source_dl: None,
            release_dl: None,
            history: Vec::new(),
            details_loading: false,
            details_branch: String::new(),
            details: None,
            details_error: None,
        }
    }

    pub fn from_saved(s: SavedGitHubRepo) -> Self {
        Self {
            id: s.id,
            owner: s.owner,
            repo: s.repo,
            url: s.url,
            save_dir: s.save_dir,
            loading: false,
            error: None,
            info: s.info,
            selected_branch: s.selected_branch,
            selected_release_idx: s.selected_release_idx,
            selected_asset_idx: s.selected_asset_idx,
            added_at: s.added_at,
            download_release_mode: false,
            source_dl: None,
            release_dl: None,
            history: s
                .history
                .into_iter()
                .map(|h| GitHubHistoryItem {
                    kind: h.kind,
                    label: h.label,
                    filename: h.filename,
                    path: h.path,
                    size: h.size,
                    ok: h.ok,
                    error: h.error,
                })
                .collect(),
            details_loading: false,
            details_branch: String::new(),
            details: None,
            details_error: None,
        }
    }

    pub fn to_saved(&self) -> SavedGitHubRepo {
        SavedGitHubRepo {
            id: self.id.clone(),
            owner: self.owner.clone(),
            repo: self.repo.clone(),
            url: self.url.clone(),
            save_dir: self.save_dir.clone(),
            selected_branch: self.selected_branch.clone(),
            selected_release_idx: self.selected_release_idx,
            selected_asset_idx: self.selected_asset_idx,
            added_at: self.added_at,
            info: self.info.clone(),
            history: self
                .history
                .iter()
                .map(|h| SavedGitHubHistoryItem {
                    kind: h.kind.clone(),
                    label: h.label.clone(),
                    filename: h.filename.clone(),
                    path: h.path.clone(),
                    size: h.size,
                    ok: h.ok,
                    error: h.error.clone(),
                })
                .collect(),
        }
    }
}

pub fn load_all() -> Vec<GitHubRepoCard> {
    let mut repos: Vec<GitHubRepoCard> = moonhunt_core::github::load_saved_repos()
        .into_iter()
        .map(GitHubRepoCard::from_saved)
        .collect();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let len = repos.len();
    let mut migrated = false;
    for (i, r) in repos.iter_mut().enumerate() {
        if r.added_at == 0 {
            r.added_at = now_ms.saturating_sub(((len - i) as u64) * 1000);
            migrated = true;
        } else if r.added_at < 10_000_000_000 {
            r.added_at = r.added_at.saturating_mul(1000);
            migrated = true;
        }
    }
    if migrated {
        save_all(&repos);
    }
    repos
}

pub fn save_all(repos: &[GitHubRepoCard]) {
    let saved: Vec<SavedGitHubRepo> = repos.iter().map(GitHubRepoCard::to_saved).collect();
    moonhunt_core::github::save_repos(&saved);
}

fn proxy_url_from_settings(s: &moonhunt_core::state::ProxySettings) -> Option<String> {
    let pt = s.proxy_type.trim();
    if pt.eq_ignore_ascii_case("none") || s.proxy_host.trim().is_empty() || s.proxy_port == 0 {
        return None;
    }
    let scheme = if pt.is_empty() { "http" } else { pt };
    if !s.proxy_user.is_empty() {
        Some(format!(
            "{scheme}://{}:{}@{}:{}",
            s.proxy_user, s.proxy_pass, s.proxy_host, s.proxy_port
        ))
    } else {
        Some(format!("{scheme}://{}:{}", s.proxy_host, s.proxy_port))
    }
}

/// Add a GitHub repository card (or refresh/focus if already present) in static phase.
pub fn add_or_focus_repo(
    state: &mut UiState,
    ctx: &Ctx,
    owner: String,
    repo: String,
    save_dir: String,
) {
    let id = format!("gh:{}/{}", owner.to_ascii_lowercase(), repo.to_ascii_lowercase());
    if let Some(existing) = state.github_repos.iter_mut().find(|r| r.id == id) {
        if !save_dir.trim().is_empty() {
            existing.save_dir = save_dir;
        }
        existing.loading = true;
        existing.error = None;
    } else {
        state
            .github_repos
            .insert(0, GitHubRepoCard::new(owner.clone(), repo.clone(), save_dir));
    }
    save_all(&state.github_repos);
    trigger_fetch_info(state, ctx, &id);
    state.toast(true, format!("GitHub repository added: {owner}/{repo}"));
}

pub fn trigger_fetch_info(state: &mut UiState, ctx: &Ctx, repo_id: &str) {
    let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) else {
        return;
    };
    card.loading = true;
    card.error = None;
    let id = card.id.clone();
    let owner = card.owner.clone();
    let repo = card.repo.clone();
    let proxy = proxy_url_from_settings(&state.settings);
    ctx.run(move |app| async move {
        match moonhunt_core::github::fetch_repo_info(&owner, &repo, proxy.as_deref()).await {
            Ok(info) => {
                app.emit(
                    "gh-repo-info",
                    serde_json::json!({ "id": id, "ok": true, "info": info }),
                );
            }
            Err(err) => {
                app.emit(
                    "gh-repo-info",
                    serde_json::json!({ "id": id, "ok": false, "error": err }),
                );
            }
        }
        Ok(String::new())
    });
}

pub fn trigger_fetch_details(state: &mut UiState, ctx: &Ctx, repo_id: &str) {
    let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) else {
        return;
    };
    card.details_loading = true;
    card.details_error = None;
    let id = card.id.clone();
    let owner = card.owner.clone();
    let repo = card.repo.clone();
    let branch = if card.selected_branch.is_empty() {
        card.info
            .as_ref()
            .map(|i| i.default_branch.clone())
            .unwrap_or_else(|| "main".to_string())
    } else {
        card.selected_branch.clone()
    };
    let proxy = proxy_url_from_settings(&state.settings);
    ctx.run(move |app| async move {
        match moonhunt_core::github::fetch_repo_details(&owner, &repo, &branch, proxy.as_deref())
            .await
        {
            Ok(details) => {
                app.emit(
                    "gh-repo-details",
                    serde_json::json!({
                        "id": id,
                        "branch": branch,
                        "ok": true,
                        "details": details,
                    }),
                );
            }
            Err(err) => {
                app.emit(
                    "gh-repo-details",
                    serde_json::json!({
                        "id": id,
                        "branch": branch,
                        "ok": false,
                        "error": err,
                    }),
                );
            }
        }
        Ok(String::new())
    });
}

fn start_source_download(state: &mut UiState, ctx: &Ctx, repo_id: &str) {
    let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) else {
        return;
    };
    if card.source_dl.is_some() {
        return;
    }
    let branch = if card.selected_branch.is_empty() {
        "main".to_string()
    } else {
        card.selected_branch.clone()
    };
    let url = format!(
        "https://github.com/{}/{}/archive/refs/heads/{}.zip",
        card.owner,
        card.repo,
        branch
    );
    let safe_branch: String = branch
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    let filename = format!("{}-{}.zip", card.repo, safe_branch);
    let label = format!("Source ({branch})");
    card.source_dl = Some(InCardDownload {
        downloaded: 0,
        total: 0,
        progress: -1.0,
        speed: 0,
        total_hint: 0,
        paused: false,
    });
    let id = card.id.clone();
    let save_dir = if card.save_dir.trim().is_empty() {
        state.settings.download_location.clone()
    } else {
        card.save_dir.clone()
    };
    let proxy = proxy_url_from_settings(&state.settings);
    ctx.run(move |app| async move {
        moonhunt_core::github::download_file_with_progress(
            app,
            id,
            "source".to_string(),
            label,
            url,
            save_dir,
            filename,
            proxy,
        )
        .await
    });
}

fn start_release_download(
    state: &mut UiState,
    ctx: &Ctx,
    repo_id: &str,
    release_idx: usize,
    asset_idx: usize,
) {
    let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) else {
        return;
    };
    if card.release_dl.is_some() {
        return;
    }
    let Some(info) = &card.info else {
        return;
    };
    let Some(rel) = info.releases.get(release_idx) else {
        return;
    };
    let (url, filename, label) = if let Some(asset) = rel.assets.get(asset_idx) {
        (
            asset.download_url.clone(),
            asset.name.clone(),
            format!("Release {} · {}", rel.tag_name, asset.name),
        )
    } else {
        let safe_tag: String = rel
            .tag_name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
            .collect();
        (
            rel.zipball_url.clone(),
            format!("{}-{}.zip", card.repo, safe_tag),
            format!("Release {} (zip)", rel.tag_name),
        )
    };

    let total_hint = rel.assets.get(asset_idx).map(|a| a.size).unwrap_or(0);
    card.release_dl = Some(InCardDownload {
        downloaded: 0,
        total: 0,
        progress: if total_hint > 0 { 0.0 } else { -1.0 },
        speed: 0,
        total_hint,
        paused: false,
    });
    let id = card.id.clone();
    let save_dir = if card.save_dir.trim().is_empty() {
        state.settings.download_location.clone()
    } else {
        card.save_dir.clone()
    };
    let proxy = proxy_url_from_settings(&state.settings);
    ctx.run(move |app| async move {
        moonhunt_core::github::download_file_with_progress(
            app,
            id,
            "release".to_string(),
            label,
            url,
            save_dir,
            filename,
            proxy,
        )
        .await
    });
}

/// Apply backend GitHub events to `UiState`. Returns `true` if handled.
pub fn apply_event(state: &mut UiState, name: &str, payload: &serde_json::Value) -> bool {
    match name {
        "gh-repo-info" => {
            let id = payload.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let ok = payload.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == id) {
                card.loading = false;
                if ok {
                    if let Some(info_v) = payload.get("info") {
                        if let Ok(info) = serde_json::from_value::<GitHubRepoInfo>(info_v.clone()) {
                            if !info.branches.contains(&card.selected_branch) {
                                card.selected_branch = info.default_branch.clone();
                            }
                            if card.selected_release_idx >= info.releases.len() {
                                card.selected_release_idx = 0;
                                card.selected_asset_idx = 0;
                            }
                            card.owner = info.owner.clone();
                            card.repo = info.repo.clone();
                            card.info = Some(info);
                            card.error = None;
                        }
                    }
                } else {
                    card.error = Some(
                        payload
                            .get("error")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Failed to load repository")
                            .to_string(),
                    );
                }
            }
            save_all(&state.github_repos);
            true
        }
        "gh-repo-details" => {
            let id = payload.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let ok = payload.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            let branch = payload
                .get("branch")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == id) {
                card.details_loading = false;
                if ok {
                    if let Some(det_v) = payload.get("details") {
                        if let Ok(det) = serde_json::from_value::<GitHubRepoDetails>(det_v.clone())
                        {
                            card.details = Some(det);
                            card.details_branch = branch;
                            card.details_error = None;
                        }
                    }
                } else {
                    card.details_error = Some(
                        payload
                            .get("error")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Failed to load repository details")
                            .to_string(),
                    );
                }
            }
            true
        }
        "gh-dl-progress" => {
            let id = payload.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let slot = payload.get("slot").and_then(|v| v.as_str()).unwrap_or("");
            let downloaded = payload.get("downloaded").and_then(|v| v.as_u64()).unwrap_or(0);
            let total = payload.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
            let progress = payload
                .get("progress")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as f32;
            let speed = payload.get("speed").and_then(|v| v.as_u64()).unwrap_or(0);
            if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == id) {
                let target = if slot == "release" {
                    &mut card.release_dl
                } else {
                    &mut card.source_dl
                };
                if let Some(dl) = target.as_mut() {
                    dl.downloaded = downloaded;
                    dl.total = total;
                    dl.progress = if total == 0 && dl.total_hint > 0 {
                        (downloaded as f32 / dl.total_hint as f32 * 100.0).clamp(0.0, 100.0)
                    } else {
                        progress
                    };
                    dl.speed = speed;
                }
            }
            true
        }
        "gh-dl-done" => {
            let id = payload.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let slot = payload.get("slot").and_then(|v| v.as_str()).unwrap_or("source");
            let ok = payload.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            let cancelled = payload
                .get("cancelled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let label = payload
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let filename = payload
                .get("filename")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let path = payload
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let size = payload.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            let error = payload
                .get("error")
                .and_then(|v| v.as_str())
                .map(str::to_owned);

            if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == id) {
                if slot == "release" {
                    card.release_dl = None;
                } else {
                    card.source_dl = None;
                }
                if !cancelled {
                    card.history.insert(
                        0,
                        GitHubHistoryItem {
                            kind: slot.to_string(),
                            label,
                            filename: filename.clone(),
                            path,
                            size,
                            ok,
                            error: error.clone(),
                        },
                    );
                }
            }
            if !cancelled {
                save_all(&state.github_repos);
            }
            if ok {
                state.toast(true, format!("Downloaded {filename}"));
            } else if cancelled {
                state.toast(true, format!("Cancelled {filename}"));
            } else if let Some(err) = error {
                state.toast(false, format!("GitHub download failed: {err}"));
            }
            true
        }
        _ => false,
    }
}

// ── Avatar cache (rounded owner avatar loaded over HTTP) ─────────────────

enum AvatarEntry {
    Loading,
    Ready(ColorImage),
    Uploaded,
    Failed,
}

static AVATAR_CACHE: OnceLock<Mutex<HashMap<String, AvatarEntry>>> = OnceLock::new();

fn avatar_cache() -> &'static Mutex<HashMap<String, AvatarEntry>> {
    AVATAR_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn draw_avatar(
    ui: &mut Ui,
    rect: Rect,
    avatar_url: &str,
    corner_radius: u8,
    proxy: Option<String>,
    p: &tokens::Palette,
) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let ctx = ui.ctx().clone();
    if !avatar_url.is_empty() {
        let tex_id = egui::Id::unique(("gh-avatar-tex", avatar_url));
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
            let mut map = avatar_cache().lock().unwrap_or_else(|e| e.into_inner());
            if matches!(map.get(avatar_url), Some(AvatarEntry::Ready(_))) {
                if let Some(AvatarEntry::Ready(img)) = map.insert(avatar_url.to_string(), AvatarEntry::Uploaded) {
                    Act::Upload(img)
                } else {
                    Act::Skip
                }
            } else {
                match map.get(avatar_url) {
                    None => {
                        map.insert(avatar_url.to_string(), AvatarEntry::Loading);
                        Act::Spawn
                    }
                    _ => Act::Skip,
                }
            }
        };
        match act {
            Act::Upload(img) => {
                let tex = ctx.load_texture(
                    format!("gh-avatar-{avatar_url}"),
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
                let url_bg = avatar_url.to_string();
                let ctx_bg = ctx.clone();
                std::thread::spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build();
                    let entry = rt
                        .ok()
                        .and_then(|rt| {
                            rt.block_on(moonhunt_core::github::fetch_avatar_bytes(
                                &url_bg,
                                proxy.as_deref(),
                            ))
                            .ok()
                        })
                        .and_then(|bytes| decode_rounded_avatar(&bytes))
                        .map(AvatarEntry::Ready)
                        .unwrap_or(AvatarEntry::Failed);
                    {
                        let mut map = avatar_cache().lock().unwrap_or_else(|e| e.into_inner());
                        map.insert(url_bg, entry);
                    }
                    ctx_bg.request_repaint();
                });
            }
            Act::Skip => {}
        }
    }

    // Fallback rounded tile while loading.
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(corner_radius),
        mk::blend(p.bg_surface, p.accent, 0.12),
    );
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(corner_radius),
        Stroke::new(1.0, mk::blend(p.border, p.accent, 0.25)),
        StrokeKind::Inside,
    );
    mi::paint_centered(
        ui.painter(),
        rect.center(),
        "code",
        (rect.width() * 0.4).clamp(18.0, 32.0),
        p.accent_strong,
    );
}

fn decode_rounded_avatar(bytes: &[u8]) -> Option<ColorImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let side = w.min(h);
    let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let sz = 96u32;
    let resized = cropped
        .resize_exact(sz, sz, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let mut raw = resized.into_raw();
    let half = sz as f32 * 0.5;
    let r = 12.0_f32;
    let inner = half - r;
    for y in 0..sz {
        let py = y as f32 + 0.5 - half;
        for x in 0..sz {
            let px = x as f32 + 0.5 - half;
            let qx = px.abs() - inner;
            let qy = py.abs() - inner;
            let dist = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt()
                + qx.max(qy).min(0.0)
                - r;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            let idx = ((y * sz + x) * 4 + 3) as usize;
            raw[idx] = ((raw[idx] as f32) * cov).round() as u8;
        }
    }
    Some(ColorImage::from_rgba_unmultiplied([sz as usize, sz as usize], &raw))
}

fn format_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

// ── GitHub Repo Card in the Downloads List ───────────────────────────────

pub fn draw_single_repo_card(state: &mut UiState, ctx: &Ctx, ui: &mut Ui, w: f32, repo_id: &str) {
    let p = mk::pal();
    let Some(snapshot) = state.github_repos.iter().find(|r| r.id == repo_id).cloned() else {
        return;
    };
    let proxy = proxy_url_from_settings(&state.settings);

    let mut want_refresh = false;
    let mut want_open_modal = false;
    let mut want_open_batch = false;
    let mut want_remove = false;
    let mut want_dl_source = false;
    let mut want_dl_release = false;
    let mut new_branch: Option<String> = None;
    let mut new_release_idx: Option<usize> = None;
    let mut new_asset_idx: Option<usize> = None;
    let mut new_dl_mode: Option<bool> = None;
    let mut open_folder_path: Option<String> = None;
    let mut toggle_pause_slot: Option<&'static str> = None;
    let mut cancel_slot: Option<&'static str> = None;

    let rect_id = egui::Id::unique(("gh-card-rect", repo_id));
    let prev_rect = ui.data(|d| d.get_temp::<Rect>(rect_id));

    // Register the card background interaction BEFORE inner widgets so that
    // ComboBoxes, buttons, and icon wells always sit on top and receive clicks
    // cleanly without triggering card clicks/double-clicks.
    let sense = if state.grab_enabled {
        Sense::click_and_drag()
    } else {
        Sense::click()
    };
    let bg_resp = prev_rect.map(|r| {
        ui.interact(
            r,
            egui::Id::unique(("gh-card-bg", repo_id)),
            sense,
        )
    });
    if state.grab_enabled
        && bg_resp.as_ref().is_some_and(|r| r.hovered())
        && state.drag_gid.is_none()
        && state.drag_group.is_none()
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    if state.grab_enabled && bg_resp.as_ref().is_some_and(|r| r.drag_started()) {
        state.drag_gid = Some(repo_id.to_owned());
        state.drag_from_group = None;
    }
    if state.grab_enabled && bg_resp.as_ref().is_some_and(|r| r.drag_stopped()) {
        state.drag_gid = None;
        crate::screens::downloads::drop_card(state, ctx, ui, repo_id, None);
    }
    if bg_resp.as_ref().is_some_and(|r| r.secondary_clicked()) {
        state.card_cm_open = true;
        state.card_cm_kind = Some(crate::state::CardKind::GitHub);
        state.card_cm_id = Some(repo_id.to_owned());
        state.card_cm_pos = ui
            .ctx()
            .pointer_interact_pos()
            .or_else(|| prev_rect.map(|r| r.center()))
            .unwrap_or_else(|| egui::pos2(200.0, 200.0));
    }
    if state.focus_gid.as_deref() == Some(repo_id) {
        state.focus_gid = None;
        if let Some(r) = prev_rect {
            ui.scroll_to_rect(r, Some(egui::Align::Center));
        }
    }
    let card_hovered = prev_rect
        .is_some_and(|r| ui.ctx().pointer_latest_pos().is_some_and(|q| r.contains(q)));
    let is_being_dragged = state.drag_gid.as_deref() == Some(repo_id);
    let is_drop_hover = state.drag_gid.as_deref().is_some_and(|g| g != repo_id)
        && prev_rect.is_some_and(|r| ui.ctx().pointer_latest_pos().is_some_and(|q| r.contains(q)));
    let press = ui.ctx().animate_bool_with_time(
        egui::Id::unique(("gh-card-press", repo_id)),
        bg_resp
            .as_ref()
            .is_some_and(|r| r.is_pointer_button_down_on()),
        0.10,
    );
    if press > 0.0 {
        ui.ctx().request_repaint();
    }
    if bg_resp.as_ref().is_some_and(|r| r.double_clicked()) {
        let in_hist = ui
            .data(|d| d.get_temp::<Rect>(egui::Id::unique(("gh-hist-rect", repo_id))))
            .is_some_and(|hr| ui.ctx().pointer_latest_pos().is_some_and(|q| hr.contains(q)));
        if !in_hist {
            want_open_modal = true;
        }
    }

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

    // Match DownloadListCard's exact `translateY(-1px)` on hover and `+1.6 * press` on click.
    if state.view_compact {
        const COMPACT_H: f32 = 48.0;
        let expand_id = egui::Id::unique(("gh-compact-expanded", repo_id));
        let mut expanded = ui.data(|d| d.get_temp::<bool>(expand_id)).unwrap_or(false);
        let has_hist = !snapshot.history.is_empty();
        let title_full = format!("{}/{}", snapshot.owner, snapshot.repo);
        let downloading = snapshot.source_dl.is_some() || snapshot.release_dl.is_some();

        if !expanded {
            let (slot_rect, _) = ui.allocate_exact_size(vec2(w, COMPACT_H), Sense::hover());
            ui.data_mut(|d| d.insert_temp(egui::Id::unique("dl_card_rect").with(repo_id), slot_rect));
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

            if downloading {
                let box_w = text_max.min(280.0);
                let box_rect = Rect::from_min_size(pos2(x0, title_cy - 10.0), vec2(box_w, 20.0));
                ui.painter().rect_filled(box_rect, CornerRadius::same(5), p.bg_surface);
                ui.painter().rect_stroke(
                    box_rect,
                    CornerRadius::same(5),
                    Stroke::new(1.0, p.border),
                    StrokeKind::Inside,
                );
                paint_dropdown_progress(
                    ui,
                    box_rect,
                    &snapshot.id,
                    snapshot.source_dl.as_ref(),
                    snapshot.release_dl.as_ref(),
                    &p,
                    &mut toggle_pause_slot,
                    &mut cancel_slot,
                );
            } else {
                let disp = if snapshot.selected_branch.is_empty() {
                    title_full.clone()
                } else {
                    format!("{title_full} ({})", snapshot.selected_branch)
                };
                let tf = FontId::new(12.5, tokens::typography::semibold_family());
                let mut clipped = disp.clone();
                if ui.painter().layout_no_wrap(clipped.clone(), tf.clone(), p.text).size().x > text_max {
                    while clipped.chars().count() > 3 {
                        clipped.pop();
                        let cand = format!("{clipped}...");
                        if ui.painter().layout_no_wrap(cand.clone(), tf.clone(), p.text).size().x <= text_max {
                            clipped = cand;
                            break;
                        }
                    }
                }
                ui.painter().text(pos2(x0, title_cy), Align2::LEFT_CENTER, clipped, tf, p.text);
            }

            // Meta line: GitHub label + loading ring / stats
            let pill_r = Rect::from_min_size(pos2(x0, meta_cy - 7.0), vec2(42.0, 14.0));
            ui.painter().rect_filled(
                pill_r,
                CornerRadius::same(4),
                mk::blend(p.bg_card, p.accent, 0.16),
            );
            ui.painter().text(
                pill_r.center(),
                Align2::CENTER_CENTER,
                "GitHub",
                FontId::new(9.0, tokens::typography::semibold_family()),
                p.accent_strong,
            );
            let mut mx = pill_r.max.x + 8.0;
            if snapshot.loading {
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
            if let Some(info) = &snapshot.info {
                let hist_s = if has_hist {
                    format!(" · {} files", snapshot.history.len())
                } else {
                    String::new()
                };
                let stats_s = format!(
                    "{} stars · {} forks · {}{}",
                    format_count(info.stars),
                    format_count(info.forks),
                    info.language.as_deref().filter(|s| !s.is_empty()).unwrap_or("Repo"),
                    hist_s,
                );
                let meta_clip = Rect::from_min_max(
                    pos2(mx, meta_cy - 8.0),
                    pos2((actions_x - 8.0).max(mx + 20.0), meta_cy + 8.0),
                );
                ui.painter().with_clip_rect(meta_clip).text(
                    pos2(mx, meta_cy),
                    Align2::LEFT_CENTER,
                    stats_s,
                    FontId::proportional(10.0),
                    p.text_muted,
                );
            } else if let Some(err) = &snapshot.error {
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
                if icon_well(ui, "checklist", "Select versions to download", p.accent_strong, &p) {
                    want_open_batch = true;
                }
                if icon_well(ui, "refresh", "Refresh metadata", p.text, &p) {
                    want_refresh = true;
                }
                if icon_well(ui, "close", "Remove repository", p.status_error, &p) {
                    want_remove = true;
                }
            });

            ui.data_mut(|d| d.insert_temp(rect_id, slot_rect));
            if let Some(ref br) = bg_resp {
                gh_card_ripple(ui, repo_id, card_rect, br, p.accent);
            }
        } else {
            let vis_hist = if has_hist { snapshot.history.len().min(5) } else { 0 };
            let hist_row_h = 28.0_f32;
            let hist_gap = 4.0_f32;
            let container_fill = mk::blend(p.bg_card, p.accent_strong, if card_hovered { 0.06 } else { 0.03 });
            let container_border = if is_drop_hover {
                p.accent
            } else if card_hovered {
                mk::blend(p.border, p.accent_strong, 0.34)
            } else {
                mk::blend(p.border, p.accent_strong, 0.20)
            };
            let container_border = if press > 0.0 {
                mk::blend(container_border, p.accent, 0.45 * press)
            } else {
                container_border
            };

            let card_frame = Frame::new()
                .fill(container_fill)
                .stroke(Stroke::new(1.0, container_border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(12, 8));

            let frame_resp = card_frame.show(ui, |ui| {
                let inner_w = (w - 26.0).max(200.0);
                ui.set_min_width(inner_w);
                ui.set_max_width(inner_w);
                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);

                // Row 1: Repo/branch dropdown (or live progress) + GitHub pill + spinner + stats | collapse + action icons
                ui.horizontal(|ui| {
                    let actions_w = 112.0;
                    let left_w = (inner_w - actions_w - 12.0).max(160.0);
                    ui.allocate_ui_with_layout(
                        vec2(left_w, 26.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                            if let Some(info) = &snapshot.info {
                                let mut cur_branch = snapshot.selected_branch.clone();
                                let label = format!("{title_full} ({cur_branch})");
                                let box_w = (left_w * 0.45).clamp(150.0, 260.0);
                                let box_h = 24.0;
                                if downloading {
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
                                    paint_dropdown_progress(
                                        ui,
                                        box_rect,
                                        &snapshot.id,
                                        snapshot.source_dl.as_ref(),
                                        snapshot.release_dl.as_ref(),
                                        &p,
                                        &mut toggle_pause_slot,
                                        &mut cancel_slot,
                                    );
                                    box_resp.on_hover_text(label.as_str());
                                } else {
                                    egui::ComboBox::from_id_salt(("gh-branch-c", &snapshot.id))
                                        .selected_text(
                                            egui::RichText::new(&label)
                                                .size(12.5)
                                                .strong()
                                                .color(p.text),
                                        )
                                        .width(box_w)
                                        .show_ui(ui, |ui| {
                                            for b in &info.branches {
                                                if ui
                                                    .selectable_value(&mut cur_branch, b.clone(), b)
                                                    .clicked()
                                                {
                                                    new_branch = Some(b.clone());
                                                }
                                            }
                                        });
                                }
                            } else {
                                ui.label(
                                    egui::RichText::new(&title_full)
                                        .size(12.5)
                                        .strong()
                                        .color(p.text),
                                );
                            }

                            let pill_bg = mk::blend(p.bg_card, p.accent, 0.16);
                            let (pr, _) = ui.allocate_exact_size(vec2(44.0, 17.0), Sense::hover());
                            ui.painter().rect_filled(pr, CornerRadius::same(99), pill_bg);
                            ui.painter().text(
                                pr.center(),
                                Align2::CENTER_CENTER,
                                "GitHub",
                                FontId::new(9.5, tokens::typography::semibold_family()),
                                p.accent_strong,
                            );

                            if snapshot.loading {
                                let (rr, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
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

                            if let Some(info) = &snapshot.info {
                                let stats_s = format!(
                                    "{} stars · {} forks · {}",
                                    format_count(info.stars),
                                    format_count(info.forks),
                                    info.language.as_deref().filter(|s| !s.is_empty()).unwrap_or("Repo")
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(stats_s)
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
                        if icon_well(ui, "close", "Remove repository", p.status_error, &p) {
                            want_remove = true;
                        }
                        if icon_well(ui, "refresh", "Refresh metadata", p.text, &p) {
                            want_refresh = true;
                        }
                        if icon_well(
                            ui,
                            "checklist",
                            "Select versions to download",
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

                // Row 2: Mode + Release + Asset + Download button
                if let Some(info) = &snapshot.info {
                    let has_releases = !info.releases.is_empty();
                    let rel_mode = snapshot.download_release_mode && has_releases;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                        let mut mode_val = rel_mode;
                        let mode_lbl = if mode_val { "Release" } else { "Source ZIP" };
                        egui::ComboBox::from_id_salt(("gh-dl-mode-c", &snapshot.id))
                            .selected_text(mode_lbl)
                            .width(96.0)
                            .show_ui(ui, |ui| {
                                if ui.selectable_value(&mut mode_val, false, "Source ZIP").clicked() {
                                    new_dl_mode = Some(false);
                                }
                                ui.add_enabled_ui(has_releases, |ui| {
                                    if ui.selectable_value(&mut mode_val, true, "Release").clicked() {
                                        new_dl_mode = Some(true);
                                    }
                                });
                            });

                        if rel_mode {
                            let mut cur_rel_idx = snapshot
                                .selected_release_idx
                                .min(info.releases.len().saturating_sub(1));
                            let rel_label = info.releases[cur_rel_idx].tag_name.clone();
                            egui::ComboBox::from_id_salt(("gh-rel-c", &snapshot.id))
                                .selected_text(rel_label)
                                .width(84.0)
                                .show_ui(ui, |ui| {
                                    for (idx, rel) in info.releases.iter().enumerate() {
                                        let txt = if rel.prerelease {
                                            format!("{} (pre)", rel.tag_name)
                                        } else {
                                            rel.tag_name.clone()
                                        };
                                        if ui.selectable_value(&mut cur_rel_idx, idx, txt).clicked() {
                                            new_release_idx = Some(idx);
                                        }
                                    }
                                });

                            if let Some(rel) = info.releases.get(cur_rel_idx) {
                                if rel.assets.len() > 1 {
                                    let mut cur_asset_idx =
                                        snapshot.selected_asset_idx.min(rel.assets.len() - 1);
                                    let raw_name = &rel.assets[cur_asset_idx].name;
                                    let short_name = if raw_name.chars().count() > 16 {
                                        let s: String = raw_name.chars().take(14).collect();
                                        format!("{s}..")
                                    } else {
                                        raw_name.clone()
                                    };
                                    egui::ComboBox::from_id_salt(("gh-asset-c", &snapshot.id))
                                        .selected_text(short_name)
                                        .width(120.0)
                                        .show_ui(ui, |ui| {
                                            for (aidx, a) in rel.assets.iter().enumerate() {
                                                let lbl = format!("{} ({})", a.name, format_bytes(a.size));
                                                if ui.selectable_value(&mut cur_asset_idx, aidx, lbl).clicked() {
                                                    new_asset_idx = Some(aidx);
                                                }
                                            }
                                        });
                                }
                            }
                        }

                        let busy = if rel_mode {
                            snapshot.release_dl.is_some()
                        } else {
                            snapshot.source_dl.is_some()
                        };
                        let dl_tip = if rel_mode { "Download Release" } else { "Download Source ZIP" };
                        if action_icon_button(
                            ui,
                            if busy {
                                "hourglass_top"
                            } else if rel_mode {
                                "download"
                            } else {
                                "folder_zip"
                            },
                            dl_tip,
                            !busy,
                            &p,
                        ) {
                            if rel_mode {
                                want_dl_release = true;
                            } else {
                                want_dl_source = true;
                            }
                        }
                    });
                } else if let Some(err) = &snapshot.error {
                    ui.add(
                        egui::Label::new(egui::RichText::new(err).size(11.0).color(p.status_error))
                            .truncate(),
                    );
                } else {
                    ui.label(
                        egui::RichText::new("Fetching repository metadata from GitHub...")
                            .size(11.0)
                            .color(p.text_muted),
                    );
                }

                // History underneath like group child cards
                if vis_hist > 0 {
                    ui.add_space(4.0);
                    let hist_rect_start = ui.cursor().min;
                    let scroll_h = vis_hist as f32 * hist_row_h + (vis_hist as f32 - 1.0) * hist_gap;
                    let hist_key = egui::Id::unique(("gh-hist-as", repo_id));
                    let mut sa = ScrollArea::vertical()
                        .id_salt(("gh-hist-c", repo_id))
                        .max_height(scroll_h)
                        .auto_shrink([false, true]);
                    if let Some(y) = take_hist_autoscroll_y(ui.ctx(), hist_key) {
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
                                    egui::Id::unique(("gh-chrow", &snapshot.id, hidx)),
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
                                gh_card_ripple(
                                    ui,
                                    &format!("{}-ch-{hidx}", snapshot.id),
                                    row_r,
                                    &row_resp,
                                    p.accent,
                                );

                                let (tag, tag_col) = if item.kind == "release" {
                                    ("REL", p.status_complete)
                                } else {
                                    ("SRC", p.accent_strong)
                                };
                                let tag_r = Rect::from_min_size(
                                    pos2(row_r.min.x + 8.0, row_r.center().y - 7.5),
                                    vec2(26.0, 15.0),
                                );
                                ui.painter().rect_filled(
                                    tag_r,
                                    CornerRadius::same(99),
                                    mk::blend(p.bg_card, tag_col, 0.14),
                                );
                                ui.painter().text(
                                    tag_r.center(),
                                    Align2::CENTER_CENTER,
                                    tag,
                                    FontId::new(9.0, tokens::typography::semibold_family()),
                                    tag_col,
                                );
                                let size_s = if item.ok && item.size > 0 {
                                    format_bytes(item.size)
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
                                    &item.filename,
                                    FontId::proportional(11.0),
                                    if item.ok { p.text } else { p.status_error },
                                );
                                if row_resp.double_clicked() && item.ok && !item.path.is_empty() {
                                    open_folder_path = Some(item.path.clone());
                                }
                                history_hover_tooltip(
                                    ui,
                                    row_resp,
                                    ("gh-chist-hov", repo_id, hidx),
                                    &item.filename,
                                    item.ok && !item.path.is_empty(),
                                );
                            }
                        });
                    let hist_box = Rect::from_min_max(hist_rect_start, sa_out.inner_rect.max);
                    ui.data_mut(|d| {
                        d.insert_temp(egui::Id::unique(("gh-hist-rect", repo_id)), hist_box);
                    });
                    if apply_hist_autoscroll(ui.ctx(), hist_key, sa_out.state, sa_out.content_size.y, sa_out.inner_rect.height(), hist_box)
                        || (ui.rect_contains_pointer(hist_box) && snapshot.history.len() > vis_hist)
                    {
                        ui.ctx().input_mut(|i| {
                            i.smooth_scroll_delta = egui::Vec2::ZERO;
                        });
                    }
                }
            });
            let slot_rect = frame_resp.response.rect;
            ui.data_mut(|d| d.insert_temp(egui::Id::unique("dl_card_rect").with(repo_id), slot_rect));
            ui.data_mut(|d| d.insert_temp(rect_id, slot_rect));
            if let Some(ref br) = bg_resp {
                gh_card_ripple(ui, repo_id, slot_rect, br, p.accent);
            }
        }
    } else {
    // Match DownloadListCard's exact `translateY(-1px)` on hover and `+1.6 * press` on click.
    let (slot_rect, _) = ui.allocate_exact_size(vec2(w, 120.6), Sense::hover());
    ui.data_mut(|d| d.insert_temp(egui::Id::unique("dl_card_rect").with(repo_id), slot_rect));
    let lift_y = if is_being_dragged {
        0.0
    } else if card_hovered {
        -1.0
    } else {
        0.0
    } + 1.6 * press;
    let card_rect = slot_rect.translate(vec2(0.0, lift_y));

    if card_hovered {
        ui.painter().extend(crate::ui::shade::soft_shadow_shapes(
            card_rect,
            12,
            Color32::BLACK,
            4.0,
            16.0,
            26,
        ));
    }

    ui.painter().rect_filled(card_rect, CornerRadius::same(12), p.bg_card);
    ui.painter().rect_stroke(
        card_rect,
        CornerRadius::same(12),
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    let inner_rect = card_rect.shrink2(vec2(16.0, 13.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner_rect));
    {
        let ui = &mut child;
            let inner_w = (w - 32.0).max(200.0);
            ui.set_width(inner_w);
            ui.set_min_height(94.6);
            ui.set_max_height(94.6);
            ui.spacing_mut().item_spacing = vec2(8.0, 5.0);

            let right_area_w = (inner_w - 88.0 - 14.0).max(200.0);
            let actions_w = 30.0;
            let show_hist_side = right_area_w >= 460.0;
            let hist_w = if show_hist_side { 220.0 } else { 0.0 };
            let hist_gap = if show_hist_side { 10.0 } else { 0.0 };
            let mid_w = (right_area_w - hist_w - hist_gap - actions_w - 8.0).max(220.0);

            ui.horizontal_top(|ui| {
                // ── Left: Rounded owner avatar preview (88×88, centered vertically to match DownloadListCard) ──
                let av_col_resp = ui.allocate_ui_with_layout(
                    vec2(88.0, 94.6),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.add_space(3.3);
                        let (av_rect, av_resp) = ui.allocate_exact_size(vec2(88.0, 88.0), Sense::click());
                        let avatar_url = if state.settings.performance_mode {
                            ""
                        } else {
                            snapshot
                                .info
                                .as_ref()
                                .map(|i| i.avatar_url.as_str())
                                .unwrap_or("")
                        };
                        draw_avatar(ui, av_rect, avatar_url, 10, proxy.clone(), &p);
                        av_resp
                    },
                );
                if av_col_resp.inner.double_clicked() {
                    want_open_modal = true;
                }

                ui.add_space(6.0);

                // ── Middle column: name/branch dropdown, stats, download mode/action, split progress ──
                ui.allocate_ui_with_layout(
                    vec2(mid_w, 94.6),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_max_width(mid_w);
                        ui.set_max_height(94.6);
                        ui.spacing_mut().item_spacing = vec2(6.0, 5.0);

                        // Top row: repo name itself is the branch dropdown (+ merged progress fill inside it) + GitHub pill + loading ring
                        ui.horizontal(|ui| {
                            let title_full = format!("{}/{}", snapshot.owner, snapshot.repo);
                            if let Some(info) = &snapshot.info {
                                let mut cur_branch = snapshot.selected_branch.clone();
                                let label = format!("{title_full} ({cur_branch})");
                                let downloading =
                                    snapshot.source_dl.is_some() || snapshot.release_dl.is_some();
                                let box_h_id = egui::Id::unique(("gh-branch-h", &snapshot.id));
                                if downloading {
                                    let box_w = (mid_w - 86.0).clamp(150.0, 290.0);
                                    let fallback_h = (ui.spacing().interact_size.y
                                        + ui.spacing().button_padding.y * 2.0)
                                        .max(28.0);
                                    let box_h = ui
                                        .data(|d| d.get_temp::<f32>(box_h_id))
                                        .unwrap_or(fallback_h);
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
                                    paint_dropdown_progress(
                                        ui,
                                        box_rect,
                                        &snapshot.id,
                                        snapshot.source_dl.as_ref(),
                                        snapshot.release_dl.as_ref(),
                                        &p,
                                        &mut toggle_pause_slot,
                                        &mut cancel_slot,
                                    );
                                    box_resp.on_hover_text(label.as_str());
                                } else {
                                    let cb_resp = egui::ComboBox::from_id_salt(("gh-branch", &snapshot.id))
                                        .selected_text(
                                            egui::RichText::new(label)
                                                .size(13.5)
                                                .strong()
                                                .color(p.text),
                                        )
                                        .width((mid_w - 86.0).clamp(150.0, 290.0))
                                        .show_ui(ui, |ui| {
                                            for b in &info.branches {
                                                if ui
                                                    .selectable_value(&mut cur_branch, b.clone(), b)
                                                    .clicked()
                                                {
                                                    new_branch = Some(b.clone());
                                                }
                                            }
                                        })
                                        .response;
                                    ui.data_mut(|d| d.insert_temp(box_h_id, cb_resp.rect.height()));
                                }
                            } else {
                                let title_resp = ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&title_full)
                                            .size(13.5)
                                            .strong()
                                            .color(p.text),
                                    )
                                    .sense(Sense::click()),
                                );
                                if title_resp.double_clicked() {
                                    want_open_modal = true;
                                }
                            }

                            paint_small_pill(
                                ui,
                                "GitHub",
                                p.accent_strong,
                                mk::blend(p.bg_card, p.accent, 0.14),
                            );

                            if snapshot.loading
                                || snapshot.source_dl.is_some()
                                || snapshot.release_dl.is_some()
                            {
                                let (sr, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                                paint_loading_ring(ui, sr.center(), 5.5, 2.0, p.accent_strong);
                            } else if snapshot.error.is_some() {
                                paint_small_pill(
                                    ui,
                                    "ERROR",
                                    p.status_error,
                                    mk::blend(p.bg_card, p.status_error, 0.14),
                                );
                            }
                        });

                        // Stats row: Stars, Forks, Watchers + language/error
                        if let Some(info) = &snapshot.info {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = vec2(10.0, 0.0);
                                paint_stat_chip(
                                    ui,
                                    "star",
                                    &format_count(info.stars),
                                    "Stars",
                                    Color32::from_rgb(0xfb, 0xbf, 0x24),
                                    &p,
                                );
                                paint_stat_chip(
                                    ui,
                                    "call_split",
                                    &format_count(info.forks),
                                    "Forks",
                                    p.accent_strong,
                                    &p,
                                );
                                paint_stat_chip(
                                    ui,
                                    "visibility",
                                    &format_count(info.watchers),
                                    "Watchers",
                                    Color32::from_rgb(0x38, 0xbd, 0xf8),
                                    &p,
                                );
                                if let Some(lang) = &info.language {
                                    ui.label(
                                        egui::RichText::new(lang)
                                            .size(11.0)
                                            .color(p.text_dim),
                                    );
                                }
                            });
                        } else if let Some(err) = &snapshot.error {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(err)
                                        .size(11.5)
                                        .color(p.status_error),
                                )
                                .truncate(),
                            );
                        } else {
                            ui.label(
                                egui::RichText::new(
                                    "Fetching repository metadata from GitHub...",
                                )
                                .size(11.5)
                                .color(p.text_muted),
                            );
                        }

                        // Single-row Controls: Mode dropdown (Source ZIP / Release) + Release/Asset pickers + Download button
                        if let Some(info) = &snapshot.info {
                            let has_releases = !info.releases.is_empty();
                            let rel_mode = snapshot.download_release_mode && has_releases;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 0.0);

                                // Mode selector: Source ZIP vs Release
                                let mut mode_val = rel_mode;
                                let mode_lbl = if mode_val { "Release" } else { "Source ZIP" };
                                egui::ComboBox::from_id_salt(("gh-dl-mode", &snapshot.id))
                                    .selected_text(mode_lbl)
                                    .width(96.0)
                                    .show_ui(ui, |ui| {
                                        if ui
                                            .selectable_value(&mut mode_val, false, "Source ZIP")
                                            .clicked()
                                        {
                                            new_dl_mode = Some(false);
                                        }
                                        ui.add_enabled_ui(has_releases, |ui| {
                                            if ui
                                                .selectable_value(&mut mode_val, true, "Release")
                                                .clicked()
                                            {
                                                new_dl_mode = Some(true);
                                            }
                                        });
                                    });

                                // Release + Asset selectors when Release mode is chosen
                                if rel_mode {
                                    let mut cur_rel_idx = snapshot
                                        .selected_release_idx
                                        .min(info.releases.len().saturating_sub(1));
                                    let rel_label = info.releases[cur_rel_idx].tag_name.clone();
                                    egui::ComboBox::from_id_salt(("gh-rel", &snapshot.id))
                                        .selected_text(rel_label)
                                        .width(84.0)
                                        .show_ui(ui, |ui| {
                                            for (idx, rel) in info.releases.iter().enumerate() {
                                                let txt = if rel.prerelease {
                                                    format!("{} (pre)", rel.tag_name)
                                                } else {
                                                    rel.tag_name.clone()
                                                };
                                                if ui
                                                    .selectable_value(&mut cur_rel_idx, idx, txt)
                                                    .clicked()
                                                {
                                                    new_release_idx = Some(idx);
                                                }
                                            }
                                        });

                                    if let Some(rel) = info.releases.get(cur_rel_idx) {
                                        if rel.assets.len() > 1 {
                                            let mut cur_asset_idx = snapshot
                                                .selected_asset_idx
                                                .min(rel.assets.len() - 1);
                                            let raw_name = &rel.assets[cur_asset_idx].name;
                                            let short_name = if raw_name.chars().count() > 13 {
                                                let s: String = raw_name.chars().take(11).collect();
                                                format!("{s}..")
                                            } else {
                                                raw_name.clone()
                                            };
                                            egui::ComboBox::from_id_salt(("gh-asset", &snapshot.id))
                                                .selected_text(short_name)
                                                .width(98.0)
                                                .show_ui(ui, |ui| {
                                                    for (aidx, a) in rel.assets.iter().enumerate() {
                                                        let lbl = format!(
                                                            "{} ({})",
                                                            a.name,
                                                            format_bytes(a.size)
                                                        );
                                                        if ui
                                                            .selectable_value(
                                                                &mut cur_asset_idx,
                                                                aidx,
                                                                lbl,
                                                            )
                                                            .clicked()
                                                        {
                                                            new_asset_idx = Some(aidx);
                                                        }
                                                    }
                                                });
                                        }
                                    }
                                }

                                // Icon-only Download button for selected mode
                                let busy = if rel_mode {
                                    snapshot.release_dl.is_some()
                                } else {
                                    snapshot.source_dl.is_some()
                                };
                                let dl_tip = if rel_mode {
                                    "Download Release"
                                } else {
                                    "Download Source ZIP"
                                };
                                if action_icon_button(
                                    ui,
                                    if busy {
                                        "hourglass_top"
                                    } else if rel_mode {
                                        "download"
                                    } else {
                                        "folder_zip"
                                    },
                                    dl_tip,
                                    !busy,
                                    &p,
                                ) {
                                    if rel_mode {
                                        want_dl_release = true;
                                    } else {
                                        want_dl_source = true;
                                    }
                                }
                            });
                        }
                    },
                );

                // ── Right edge: Close at top-right, Refresh at bottom-right + pinned history to their left ──
                ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                    ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
                    ui.allocate_ui_with_layout(
                        vec2(26.0, 94.6),
                        egui::Layout::top_down(egui::Align::Center),
                        |ui| {
                            if icon_well(ui, "close", "Remove repository", p.status_error, &p) {
                                want_remove = true;
                            }
                            ui.add_space(8.3);
                            if icon_well(
                                ui,
                                "checklist",
                                "Select versions to download",
                                p.accent_strong,
                                &p,
                            ) {
                                want_open_batch = true;
                            }
                            ui.add_space(8.3);
                            if icon_well(ui, "refresh", "Refresh metadata", p.text, &p) {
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
                                        let hist_key = egui::Id::unique(("gh-hist-as", &snapshot.id));
                                        let mut sa = ScrollArea::vertical()
                                            .id_salt(("gh-hist", &snapshot.id))
                                            .max_height(92.0)
                                            .auto_shrink([false, true]);
                                        if let Some(y) = take_hist_autoscroll_y(ui.ctx(), hist_key) {
                                            sa = sa.vertical_scroll_offset(y);
                                        }
                                        let sa_out = sa
                                            .show(ui, |ui| {
                                                ui.spacing_mut().item_spacing = vec2(4.0, 3.0);
                                                for (hidx, item) in snapshot.history.iter().enumerate() {
                                                    let row_w = ui.available_width();
                                                    let (row_r, row_resp) = ui.allocate_exact_size(
                                                        vec2(row_w, 22.0),
                                                        Sense::click(),
                                                    );
                                                    let hov_t = ui.ctx().animate_bool_with_time(
                                                        egui::Id::unique(("gh-hrow", &snapshot.id, hidx)),
                                                        row_resp.hovered(),
                                                        0.14,
                                                    );
                                                    let press_t = ui.ctx().animate_bool_with_time(
                                                        egui::Id::unique(("gh-hpress", &snapshot.id, hidx)),
                                                        row_resp.is_pointer_button_down_on(),
                                                        0.10,
                                                    );
                                                    let bg_alpha = (0.14 * hov_t + 0.16 * press_t).min(0.32);
                                                    if bg_alpha > 0.005 {
                                                        ui.painter().rect_filled(
                                                            row_r,
                                                            CornerRadius::same(6),
                                                            mk::blend(p.bg_card, p.accent, bg_alpha),
                                                        );
                                                        ui.ctx().request_repaint();
                                                    }
                                                    gh_card_ripple(
                                                        ui,
                                                        &format!("{}-h-{hidx}", snapshot.id),
                                                        row_r,
                                                        &row_resp,
                                                        p.accent,
                                                    );
                                                    let (tag, tag_col) = if item.kind == "release" {
                                                        ("REL", p.status_complete)
                                                    } else {
                                                        ("SRC", p.accent_strong)
                                                    };
                                                    let tag_r = Rect::from_min_size(
                                                        pos2(row_r.min.x + 4.0, row_r.center().y - 7.5),
                                                        vec2(26.0, 15.0),
                                                    );
                                                    ui.painter().rect_filled(
                                                        tag_r,
                                                        CornerRadius::same(99),
                                                        mk::blend(p.bg_card, tag_col, 0.14),
                                                    );
                                                    ui.painter().text(
                                                        tag_r.center(),
                                                        Align2::CENTER_CENTER,
                                                        tag,
                                                        FontId::new(9.0, tokens::typography::semibold_family()),
                                                        tag_col,
                                                    );
                                                    let name_x = tag_r.max.x + 6.0;
                                                    let name_w = (row_r.max.x - 4.0 - name_x).max(20.0);
                                                    let name_clip = Rect::from_min_max(
                                                        pos2(name_x, row_r.min.y),
                                                        pos2(row_r.max.x - 4.0, row_r.max.y),
                                                    );
                                                    let status_col = if item.ok {
                                                        if hov_t > 0.3 { p.text } else { p.text_muted }
                                                    } else {
                                                        p.status_error
                                                    };
                                                    let mut name_disp = item.filename.clone();
                                                    let nf = FontId::proportional(10.5);
                                                    if ui
                                                        .painter()
                                                        .layout_no_wrap(name_disp.clone(), nf.clone(), status_col)
                                                        .size()
                                                        .x
                                                        > name_w
                                                    {
                                                        while name_disp.chars().count() > 3 {
                                                            name_disp.pop();
                                                            let cand = format!("{name_disp}...");
                                                            if ui
                                                                .painter()
                                                                .layout_no_wrap(cand.clone(), nf.clone(), status_col)
                                                                .size()
                                                                .x
                                                                <= name_w
                                                            {
                                                                name_disp = cand;
                                                                break;
                                                            }
                                                        }
                                                    }
                                                    ui.painter().with_clip_rect(name_clip).text(
                                                        pos2(name_x, row_r.center().y),
                                                        Align2::LEFT_CENTER,
                                                        name_disp,
                                                        nf,
                                                        status_col,
                                                    );
                                                    if row_resp.double_clicked() && item.ok && !item.path.is_empty() {
                                                        open_folder_path = Some(item.path.clone());
                                                    }
                                                    history_hover_tooltip(
                                                        ui,
                                                        row_resp,
                                                        ("gh-hist-hov", repo_id, hidx),
                                                        &item.filename,
                                                        item.ok && !item.path.is_empty(),
                                                    );
                                                }
                                            });
                                        let _ = apply_hist_autoscroll(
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
                        ui.data_mut(|d| {
                            d.insert_temp(
                                egui::Id::unique(("gh-hist-rect", repo_id)),
                                hist_resp.rect,
                            );
                        });
                        if !snapshot.history.is_empty() && ui.rect_contains_pointer(hist_resp.rect) {
                            ui.ctx().input_mut(|i| {
                                i.smooth_scroll_delta = egui::Vec2::ZERO;
                            });
                        }
                    }
                });
            });
    }

    // Save slot rect (un-translated) for next frame's background hit-test and paint click ripple.
    ui.data_mut(|d| d.insert_temp(rect_id, slot_rect));
    if let Some(ref br) = bg_resp {
        gh_card_ripple(ui, repo_id, card_rect, br, p.accent);
    }
    } // end if !state.view_compact

    // Apply deferred actions
    if let Some(b) = new_branch {
        if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) {
            card.selected_branch = b;
        }
        save_all(&state.github_repos);
    }
    if let Some(idx) = new_release_idx {
        if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) {
            card.selected_release_idx = idx;
            card.selected_asset_idx = 0;
        }
        save_all(&state.github_repos);
    }
    if let Some(aidx) = new_asset_idx {
        if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) {
            card.selected_asset_idx = aidx;
        }
        save_all(&state.github_repos);
    }
    if let Some(m) = new_dl_mode {
        if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) {
            card.download_release_mode = m;
        }
    }
    if want_refresh {
        trigger_fetch_info(state, ctx, repo_id);
    }
    if want_open_modal {
        state.gh_modal_repo_id = Some(repo_id.to_string());
        let (need_details, need_info) = state
            .github_repos
            .iter()
            .find(|r| r.id == repo_id)
            .map(|c| {
                let nd = !c.details_loading
                    && (c.details.is_none() || c.details_branch != c.selected_branch);
                let missing_dl_counts = c.info.as_ref().is_some_and(|i| {
                    !i.releases.is_empty()
                        && i.releases.iter().all(|r| r.assets.iter().all(|a| a.download_count == 0))
                });
                let ni = !c.loading && (c.info.is_none() || missing_dl_counts);
                (nd, ni)
            })
            .unwrap_or((false, false));
        if need_info {
            trigger_fetch_info(state, ctx, repo_id);
        }
        if need_details {
            trigger_fetch_details(state, ctx, repo_id);
        }
    }
    if want_dl_source {
        start_source_download(state, ctx, repo_id);
    }
    if want_dl_release {
        let (ridx, aidx) = state
            .github_repos
            .iter()
            .find(|r| r.id == repo_id)
            .map(|c| (c.selected_release_idx, c.selected_asset_idx))
            .unwrap_or((0, 0));
        start_release_download(state, ctx, repo_id, ridx, aidx);
    }
    if let Some(fp) = open_folder_path {
        if let Some(parent) = Path::new(&fp).parent() {
            let _ = moonhunt_core::util::open_path(parent);
        }
    }
    if let Some(slot) = toggle_pause_slot {
        if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) {
            let target = if slot == "release" {
                &mut card.release_dl
            } else {
                &mut card.source_dl
            };
            if let Some(dl) = target.as_mut() {
                dl.paused = !dl.paused;
                moonhunt_core::github::set_download_paused(repo_id, slot, dl.paused);
            }
        }
    }
    if let Some(slot) = cancel_slot {
        moonhunt_core::github::cancel_download(repo_id, slot);
        if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) {
            if slot == "release" {
                card.release_dl = None;
            } else {
                card.source_dl = None;
            }
        }
    }
    if want_open_batch {
        state.gh_batch_modal_repo_id = Some(repo_id.to_string());
        state.gh_batch_checked.clear();
        let need_info = state
            .github_repos
            .iter()
            .find(|r| r.id == repo_id)
            .is_some_and(|c| !c.loading && c.info.is_none());
        if need_info {
            trigger_fetch_info(state, ctx, repo_id);
        }
    }
    if want_remove {
        moonhunt_core::github::cancel_download(repo_id, "source");
        moonhunt_core::github::cancel_download(repo_id, "release");
        state.github_repos.retain(|r| r.id != repo_id);
        if state.gh_modal_repo_id.as_deref() == Some(repo_id) {
            state.gh_modal_repo_id = None;
            release_readme_images(ui.ctx());
        }
        if state.gh_batch_modal_repo_id.as_deref() == Some(repo_id) {
            state.gh_batch_modal_repo_id = None;
        }
        save_all(&state.github_repos);
    }
}

pub(crate) fn take_hist_autoscroll_y(ctx: &egui::Context, key: egui::Id) -> Option<f32> {
    let val = ctx.data(|d| d.get_temp::<f32>(key));
    if val.is_some() {
        ctx.data_mut(|d| d.remove::<f32>(key));
    }
    val
}

pub(crate) fn apply_hist_autoscroll(
    ctx: &egui::Context,
    key: egui::Id,
    state: egui::scroll_area::State,
    content_h: f32,
    view_h: f32,
    rect: Rect,
) -> bool {
    let Some(dy) = crate::autoscroll_claim_if_inside(ctx, rect) else {
        return false;
    };
    let max_y = (content_h - view_h).max(0.0);
    let next_y = (state.clamped_offset().y + dy).clamp(0.0, max_y);
    ctx.data_mut(|d| d.insert_temp(key, next_y));
    true
}

/// Paint translucent progress fill inside the repo name/branch dropdown box.
/// - 1 active download: fills the full box left-to-right.
/// - 2 simultaneous downloads: left half = Source ZIP, right half = Release.
fn paint_dropdown_progress(
    ui: &mut Ui,
    rect: Rect,
    repo_id: &str,
    source_dl: Option<&InCardDownload>,
    release_dl: Option<&InCardDownload>,
    p: &tokens::Palette,
    toggle_pause_slot: &mut Option<&'static str>,
    cancel_slot: &mut Option<&'static str>,
) {
    let inner = rect.shrink(1.0);
    if inner.width() <= 4.0 || inner.height() <= 4.0 {
        return;
    }
    let mut paint_slot = |slot_name: &'static str,
                          slot_rect: Rect,
                          dl: &InCardDownload,
                          col: Color32,
                          cr: CornerRadius,
                          with_speed: bool| {
        paint_slot_fill(ui, slot_rect, dl, col, cr);
        let text_r = slot_rect.shrink2(vec2(8.0, 0.0));
        if text_r.width() > 20.0 {
            let galley = ui.painter().layout_no_wrap(
                progress_text(dl, with_speed),
                FontId::proportional(11.5),
                p.text,
            );
            let pos = pos2(
                text_r.center().x - galley.size().x.min(text_r.width()) / 2.0,
                text_r.center().y - galley.size().y / 2.0,
            );
            ui.painter().with_clip_rect(text_r).galley(pos, galley, p.text);
        }

        let hovered = ui.rect_contains_pointer(slot_rect);
        let veil_t = ui.ctx().animate_bool_with_time(
            egui::Id::unique(("gh-prog-hov", repo_id, slot_name)),
            hovered,
            0.12,
        );
        if veil_t > 0.01 {
            // Mild frosted blur/dim veil so the Pause & Cancel buttons stand out clearly.
            let veil_alpha = (195.0 * veil_t) as u8;
            let veil_col = Color32::from_rgba_unmultiplied(15, 17, 24, veil_alpha);
            ui.painter().rect_filled(slot_rect, cr, veil_col);
            ui.painter().rect_stroke(
                slot_rect,
                cr,
                Stroke::new(1.0, Color32::from_white_alpha((36.0 * veil_t) as u8)),
                StrokeKind::Inside,
            );
        }
        if hovered {
            let btn_sz = 18.0;
            let gap = 8.0;
            let total_w = btn_sz * 2.0 + gap;
            let start_x = slot_rect.center().x - total_w / 2.0;
            let top_y = slot_rect.center().y - btn_sz / 2.0;

            let pause_r = Rect::from_min_size(pos2(start_x, top_y), vec2(btn_sz, btn_sz));
            let cancel_r = Rect::from_min_size(pos2(start_x + btn_sz + gap, top_y), vec2(btn_sz, btn_sz));

            let pause_resp = ui.interact(
                pause_r,
                egui::Id::unique(("gh-prog-pause", repo_id, slot_name)),
                Sense::click(),
            );
            let cancel_resp = ui.interact(
                cancel_r,
                egui::Id::unique(("gh-prog-cancel", repo_id, slot_name)),
                Sense::click(),
            );

            let pause_bg = if pause_resp.hovered() {
                Color32::from_rgba_unmultiplied(p.accent.r(), p.accent.g(), p.accent.b(), 72)
            } else {
                Color32::from_white_alpha(26)
            };
            ui.painter().rect_filled(pause_r, CornerRadius::same(5), pause_bg);
            mi::paint_centered(
                ui.painter(),
                pause_r.center(),
                if dl.paused { "play_arrow" } else { "pause" },
                14.0,
                if pause_resp.hovered() { p.accent_strong } else { p.text },
            );

            let cancel_bg = if cancel_resp.hovered() {
                Color32::from_rgba_unmultiplied(
                    p.status_error.r(),
                    p.status_error.g(),
                    p.status_error.b(),
                    85,
                )
            } else {
                Color32::from_white_alpha(26)
            };
            ui.painter().rect_filled(cancel_r, CornerRadius::same(5), cancel_bg);
            mi::paint_centered(
                ui.painter(),
                cancel_r.center(),
                "close",
                14.0,
                if cancel_resp.hovered() { p.status_error } else { p.text },
            );

            if pause_resp.clicked() {
                *toggle_pause_slot = Some(slot_name);
            }
            if cancel_resp.clicked() {
                *cancel_slot = Some(slot_name);
            }
            pause_resp.on_hover_text(if dl.paused { "Resume" } else { "Pause" });
            cancel_resp.on_hover_text("Cancel & remove file");
        }
    };

    match (source_dl, release_dl) {
        (Some(src), Some(rel)) => {
            let mid_x = inner.center().x;
            let left_r = Rect::from_min_max(inner.min, pos2(mid_x - 0.5, inner.max.y));
            let right_r = Rect::from_min_max(pos2(mid_x + 0.5, inner.min.y), inner.max);
            paint_slot(
                "source",
                left_r,
                src,
                p.accent,
                CornerRadius { nw: 5, sw: 5, ne: 0, se: 0 },
                false,
            );
            paint_slot(
                "release",
                right_r,
                rel,
                p.status_complete,
                CornerRadius { nw: 0, sw: 0, ne: 5, se: 5 },
                false,
            );
        }
        (Some(src), None) => {
            paint_slot("source", inner, src, p.accent, CornerRadius::same(5), true);
        }
        (None, Some(rel)) => {
            paint_slot("release", inner, rel, p.status_complete, CornerRadius::same(5), true);
        }
        (None, None) => {}
    }
}

fn paint_slot_fill(ui: &Ui, slot_rect: Rect, dl: &InCardDownload, col: Color32, cr: CornerRadius) {
    let fill_col = Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 68);
    let bar_col = Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 210);
    let paint_bar_line = |x0: f32, w: f32, left_r: u8, right_r: u8| {
        let inset_l = if left_r > 0 { (left_r as f32) * 0.6 } else { 0.0 };
        let inset_r = if right_r > 0 { (right_r as f32) * 0.6 } else { 0.0 };
        let lw = w - inset_l - inset_r;
        if lw > 1.0 {
            let line_r = Rect::from_min_size(
                pos2(x0 + inset_l, slot_rect.max.y - 2.0),
                vec2(lw, 2.0),
            );
            ui.painter()
                .with_clip_rect(slot_rect)
                .rect_filled(line_r, CornerRadius::same(1), bar_col);
        }
    };
    if dl.progress >= 0.0 {
        let frac = (dl.progress / 100.0).clamp(0.0, 1.0);
        let fw = slot_rect.width() * frac;
        if fw > 1.0 {
            let fill_cr = if frac < 0.98 {
                CornerRadius { nw: cr.nw, sw: cr.sw, ne: 2, se: 2 }
            } else {
                cr
            };
            let fill_r = Rect::from_min_size(slot_rect.min, vec2(fw, slot_rect.height()));
            ui.painter().rect_filled(fill_r, fill_cr, fill_col);
            paint_bar_line(slot_rect.min.x, fw, fill_cr.sw, fill_cr.se);
        }
    } else {
        let t = if dl.paused {
            0.34
        } else {
            ui.ctx().request_repaint();
            (ui.input(|i| i.time) as f32 * 0.85) % 1.0
        };
        let seg_w = (slot_rect.width() * 0.32).max(20.0);
        let x0 = slot_rect.min.x + (slot_rect.width() - seg_w) * t;
        let fill_r = Rect::from_min_size(pos2(x0, slot_rect.min.y), vec2(seg_w, slot_rect.height()));
        ui.painter().with_clip_rect(slot_rect).rect_filled(fill_r, cr, fill_col);
        paint_bar_line(x0, seg_w, cr.sw, cr.se);
    }
}

/// Material-style loading ring whose arc grows and shrinks while rotating.
fn paint_loading_ring(ui: &Ui, center: egui::Pos2, radius: f32, stroke_w: f32, color: Color32) {
    let t = ui.input(|i| i.time) as f32;
    let rot = t * 3.4;
    let sweep = 0.75 + 1.85 * (0.5 + 0.5 * (t * 2.4).sin());
    let start = rot;
    let end = start + sweep;
    let segs = 18usize;
    let mut pts = Vec::with_capacity(segs + 1);
    for i in 0..=segs {
        let a = start + (end - start) * (i as f32 / segs as f32);
        pts.push(pos2(center.x + radius * a.cos(), center.y + radius * a.sin()));
    }
    ui.painter()
        .add(egui::Shape::line(pts, Stroke::new(stroke_w, color)));
    ui.ctx().request_repaint();
}

fn paint_small_pill(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    let font = FontId::new(10.0, tokens::typography::semibold_family());
    let tw = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), fg)
        .size()
        .x;
    let (rect, _) = ui.allocate_exact_size(vec2(tw + 12.0, 18.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(99), bg);
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, text, font, fg);
}

fn paint_stat_chip(
    ui: &mut Ui,
    icon: &str,
    value: &str,
    tooltip: &str,
    icon_col: Color32,
    p: &tokens::Palette,
) {
    let font = FontId::new(11.0, tokens::typography::semibold_family());
    let tw = ui
        .painter()
        .layout_no_wrap(value.to_string(), font.clone(), p.text_muted)
        .size()
        .x;
    let (rect, resp) = ui.allocate_exact_size(vec2(14.0 + 4.0 + tw, 18.0), Sense::hover());
    mi::paint_centered(
        ui.painter(),
        pos2(rect.min.x + 7.0, rect.center().y),
        icon,
        13.0,
        icon_col,
    );
    ui.painter().text(
        pos2(rect.min.x + 18.0, rect.center().y),
        Align2::LEFT_CENTER,
        value,
        font,
        p.text_muted,
    );
    resp.on_hover_text(tooltip);
}

fn icon_well(ui: &mut Ui, icon: &str, tip: &str, hover_col: Color32, p: &tokens::Palette) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), p.hover_veil);
    }
    mi::paint_centered(
        ui.painter(),
        rect.center(),
        icon,
        16.0,
        if resp.hovered() { hover_col } else { p.text_muted },
    );
    let clicked = resp.clicked();
    resp.on_hover_text(tip);
    clicked
}

fn action_pill_button(
    ui: &mut Ui,
    icon: &str,
    label: &str,
    enabled: bool,
    primary: bool,
    p: &tokens::Palette,
) -> bool {
    let font = FontId::new(11.5, tokens::typography::semibold_family());
    let tw = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), p.text)
        .size()
        .x;
    let w = 10.0 + 14.0 + 5.0 + tw + 10.0;
    let (rect, resp) = ui.allocate_exact_size(
        vec2(w, 26.0),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let hovered = enabled && resp.hovered();
    let (bg, fg, border) = if primary {
        let base = if hovered {
            mk::blend(p.accent, Color32::WHITE, 0.10)
        } else {
            p.accent
        };
        let fill = if enabled { base } else { base.gamma_multiply(0.45) };
        (fill, Color32::from_rgb(0x07, 0x12, 0x1d), Color32::TRANSPARENT)
    } else {
        let fill = if hovered {
            mk::blend(p.bg_card, p.accent, 0.14)
        } else {
            p.hover_veil
        };
        let fg = if !enabled {
            p.text_dim.gamma_multiply(0.5)
        } else if hovered {
            p.accent_strong
        } else {
            p.text
        };
        (fill, fg, p.border_strong)
    };
    ui.painter().rect_filled(rect, CornerRadius::same(7), bg);
    if border != Color32::TRANSPARENT {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(7),
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
    }
    mi::paint_centered(
        ui.painter(),
        pos2(rect.min.x + 10.0 + 7.0, rect.center().y),
        icon,
        14.0,
        fg,
    );
    ui.painter().text(
        pos2(rect.min.x + 10.0 + 14.0 + 5.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        font,
        fg,
    );
    enabled && resp.clicked()
}

fn action_icon_button(
    ui: &mut Ui,
    icon: &str,
    tip: &str,
    enabled: bool,
    p: &tokens::Palette,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(
        vec2(26.0, 26.0),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let hovered = enabled && resp.hovered();
    let base = if hovered {
        mk::blend(p.accent, Color32::WHITE, 0.10)
    } else {
        p.accent
    };
    let bg = if enabled { base } else { base.gamma_multiply(0.45) };
    let fg = Color32::from_rgb(0x07, 0x12, 0x1d);
    ui.painter().rect_filled(rect, CornerRadius::same(7), bg);
    mi::paint_centered(ui.painter(), rect.center(), icon, 15.0, fg);
    let clicked = enabled && resp.clicked();
    resp.on_hover_text(tip);
    clicked
}

// ── Rounded Mini Repo Modal ──────────────────────────────────────────────

pub fn show_repo_modal(state: &mut UiState, ctx: &egui::Context, cctx: &Ctx) {
    let Some(repo_id) = state.gh_modal_repo_id.clone() else {
        return;
    };
    let Some(snapshot) = state.github_repos.iter().find(|r| r.id == repo_id) else {
        state.gh_modal_repo_id = None;
        return;
    };

    let p = mk::pal();
    let proxy = proxy_url_from_settings(&state.settings);
    let screen = ctx.content_rect();
    let mut want_close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut want_open_url: Option<String> = None;
    let mut want_dl_release: Option<(usize, usize)> = None;
    let mut want_refresh_details = false;

    let mw = (screen.width() - 64.0).clamp(540.0, 820.0);
    let mh = (screen.height() - 64.0).clamp(420.0, 620.0);
    let modal_rect = Rect::from_center_size(screen.center(), vec2(mw, mh));

    // Single Foreground Area holding both the dimmed backdrop and the modal card
    // so the backdrop can never sort above the card when reopened.
    egui::Area::new(egui::Id::unique("gh-repo-modal"))
        .fixed_pos(screen.min)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            let (bg_r, bg_resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter()
                .rect_filled(bg_r, CornerRadius::same(0), Color32::from_black_alpha(150));
            if bg_resp.clicked() {
                if let Some(pos) = ui.ctx().pointer_interact_pos() {
                    if !modal_rect.contains(pos) {
                        want_close = true;
                    }
                }
            }

            // Soft outer shadow
            ui.painter().extend(crate::ui::shade::soft_shadow_shapes(
                modal_rect,
                16,
                Color32::BLACK,
                12.0,
                32.0,
                110,
            ));

            ui.scope_builder(egui::UiBuilder::new().max_rect(modal_rect), |ui| {
                Frame::new()
                .fill(p.bg_card)
                .stroke(Stroke::new(1.0, p.border_strong))
                .corner_radius(CornerRadius::same(16))
                .inner_margin(Margin::same(18))
                .show(ui, |ui| {
                    ui.set_min_size(vec2(mw - 36.0, mh - 36.0));
                    ui.set_max_size(vec2(mw - 36.0, mh - 36.0));
                    ui.spacing_mut().item_spacing = vec2(8.0, 10.0);

                    // ── Modal Header ──
                    ui.horizontal(|ui| {
                        let (av_r, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
                        let av_url = snapshot
                            .info
                            .as_ref()
                            .map(|i| i.avatar_url.as_str())
                            .unwrap_or("");
                        draw_avatar(ui, av_r, av_url, 10, proxy.clone(), &p);

                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 3.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(format!("{}/{}", snapshot.owner, snapshot.repo))
                                        .size(16.0)
                                        .strong()
                                        .color(p.text),
                                );
                                paint_small_pill(
                                    ui,
                                    &snapshot.selected_branch,
                                    p.accent_strong,
                                    mk::blend(p.bg_card, p.accent, 0.14),
                                );
                            });
                            if let Some(info) = &snapshot.info {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(12.0, 0.0);
                                    paint_stat_chip(ui, "star", &format_count(info.stars), "Stars", Color32::from_rgb(0xfb, 0xbf, 0x24), &p);
                                    paint_stat_chip(ui, "call_split", &format_count(info.forks), "Forks", p.accent_strong, &p);
                                    paint_stat_chip(ui, "visibility", &format_count(info.watchers), "Watchers", Color32::from_rgb(0x38, 0xbd, 0xf8), &p);
                                });
                            }
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_well(ui, "close", "Close (Esc)", p.status_error, &p) {
                                want_close = true;
                            }
                            if icon_well(ui, "open_in_new", "Open on GitHub", p.accent_strong, &p) {
                                want_open_url = Some(snapshot.url.clone());
                            }
                            if icon_well(ui, "refresh", "Refresh files & README", p.text, &p) {
                                want_refresh_details = true;
                            }
                        });
                    });

                    // Divider
                    let (div, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                    ui.painter().rect_filled(div, CornerRadius::same(0), p.border);

                    // ── Two-column body (strictly bounded to mw × body_h) ──
                    let body_h = ui.available_height().max(200.0);
                    let total_w = (mw - 36.0).max(400.0);
                    let right_w = (total_w * 0.32).clamp(190.0, 250.0);
                    let left_w = (total_w - right_w - 14.0).max(260.0);

                    let body_rect = Rect::from_min_size(ui.cursor().min, vec2(total_w, body_h));
                    ui.scope_builder(egui::UiBuilder::new().max_rect(body_rect), |ui| {
                        ui.set_clip_rect(body_rect);
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing = vec2(14.0, 0.0);

                            // ── Left column: Files (collapsible), README, Releases ──
                            ui.allocate_ui_with_layout(
                                vec2(left_w, body_h),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    ui.set_max_width(left_w);
                                    ui.set_max_height(body_h);
                                    ScrollArea::vertical()
                                        .id_salt(("gh-modal-left", &snapshot.id))
                                        .max_height(body_h)
                                        .max_width(left_w)
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                            let inner_l = (left_w - 12.0).max(200.0);
                                            ui.set_width(inner_l);
                                            ui.set_max_width(inner_l);
                                            ui.spacing_mut().item_spacing = vec2(6.0, 10.0);

                                            // 0. Latest Commit banner
                                            if let Some(commit) = snapshot
                                                .details
                                                .as_ref()
                                                .and_then(|d| d.last_commit.as_ref())
                                            {
                                                modal_section_card(ui, "history", "Latest Commit", &p, |ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(&commit.message)
                                                                .size(12.0)
                                                                .strong()
                                                                .color(p.text),
                                                        )
                                                        .wrap(),
                                                    );
                                                    ui.horizontal(|ui| {
                                                        if !commit.author.is_empty() {
                                                            ui.label(
                                                                egui::RichText::new(&commit.author)
                                                                    .size(11.0)
                                                                    .color(p.accent_strong),
                                                            );
                                                        }
                                                        if !commit.sha.is_empty() {
                                                            paint_small_pill(
                                                                ui,
                                                                &commit.sha,
                                                                p.text_muted,
                                                                p.hover_veil,
                                                            );
                                                        }
                                                        if let Some(dt) = commit.date.get(..10) {
                                                            let tm = commit.date.get(11..16).unwrap_or("");
                                                            let when = if tm.is_empty() {
                                                                dt.to_string()
                                                            } else {
                                                                format!("{dt} {tm} UTC")
                                                            };
                                                            ui.label(
                                                                egui::RichText::new(when)
                                                                    .size(10.5)
                                                                    .color(p.text_dim),
                                                            );
                                                        }
                                                    });
                                                });
                                            }

                                            // 1. Collapsible Files section (collapsed by default)
                                            let files_id = egui::Id::unique(("gh-files-exp", &snapshot.id));
                                            let mut files_open = ui
                                                .data(|d| d.get_temp::<bool>(files_id))
                                                .unwrap_or(false);
                                            let file_count = snapshot
                                                .details
                                                .as_ref()
                                                .map(|d| d.files.len())
                                                .unwrap_or(0);
                                            let files_title = if file_count > 0 {
                                                format!("Files ({file_count})")
                                            } else {
                                                "Files".to_string()
                                            };
                                            modal_collapsible_card(
                                                ui,
                                                "folder",
                                                &files_title,
                                                &mut files_open,
                                                &p,
                                                |ui| {
                                                    if snapshot.details_loading {
                                                        ui.label(egui::RichText::new("Loading repository files...").size(11.5).color(p.text_muted));
                                                    } else if let Some(err) = &snapshot.details_error {
                                                        ui.label(egui::RichText::new(err).size(11.5).color(p.status_error));
                                                    } else if let Some(det) = &snapshot.details {
                                                        if det.files.is_empty() {
                                                            ui.label(egui::RichText::new("No files found.").size(11.5).color(p.text_dim));
                                                        } else {
                                                            for (idx, f) in det.files.iter().enumerate() {
                                                                ui.horizontal(|ui| {
                                                                    let (ic, col) = if f.kind == "dir" {
                                                                        ("folder", p.accent_strong)
                                                                    } else {
                                                                        ("description", p.text_muted)
                                                                    };
                                                                    let (ir, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
                                                                    mi::paint_centered(ui.painter(), ir.center(), ic, 14.0, col);
                                                                    ui.label(egui::RichText::new(&f.name).size(12.0).color(p.text));
                                                                    if f.kind != "dir" && f.size > 0 {
                                                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                                            ui.label(egui::RichText::new(format_bytes(f.size)).size(10.5).color(p.text_dim));
                                                                        });
                                                                    }
                                                                });
                                                                if idx + 1 < det.files.len() {
                                                                    let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                                                                    ui.painter().rect_filled(line, CornerRadius::same(0), p.border.gamma_multiply(0.5));
                                                                }
                                                            }
                                                        }
                                                    }
                                                },
                                            );
                                            ui.data_mut(|d| d.insert_temp(files_id, files_open));

                                            // 2. README (GitHub-style Markdown rendering with live images & badges)
                                            modal_section_card(ui, "article", "README", &p, |ui| {
                                                if snapshot.details_loading {
                                                    ui.label(egui::RichText::new("Loading README...").size(11.5).color(p.text_muted));
                                                } else if let Some(readme) = snapshot.details.as_ref().and_then(|d| d.readme.as_deref()) {
                                                    let md_ctx = ReadmeCtx {
                                                        owner: &snapshot.owner,
                                                        repo: &snapshot.repo,
                                                        branch: &snapshot.selected_branch,
                                                        info: snapshot.info.as_ref(),
                                                        proxy: proxy.as_deref(),
                                                    };
                                                    render_github_markdown(ui, readme, &md_ctx, &p, &mut want_open_url);
                                                } else {
                                                    ui.label(egui::RichText::new("No README found.").size(11.5).color(p.text_dim));
                                                }
                                            });

                                            // 3. Releases
                                            modal_section_card(ui, "new_releases", "Releases", &p, |ui| {
                                                if let Some(info) = &snapshot.info {
                                                    if info.releases.is_empty() {
                                                        ui.label(egui::RichText::new("No published releases.").size(11.5).color(p.text_dim));
                                                    } else {
                                                        for (ridx, rel) in info.releases.iter().take(10).enumerate() {
                                                            ui.horizontal(|ui| {
                                                                ui.label(
                                                                    egui::RichText::new(&rel.tag_name)
                                                                        .size(12.5)
                                                                        .strong()
                                                                        .color(p.accent_strong),
                                                                );
                                                                if rel.name != rel.tag_name {
                                                                    ui.add(
                                                                        egui::Label::new(
                                                                            egui::RichText::new(&rel.name).size(11.5).color(p.text),
                                                                        )
                                                                        .truncate(),
                                                                    );
                                                                }
                                                                if let Some(date) = rel.published_at.get(..10) {
                                                                    ui.label(egui::RichText::new(date).size(10.5).color(p.text_dim));
                                                                }
                                                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                                    if action_pill_button(
                                                                        ui,
                                                                        "download",
                                                                        "Download",
                                                                        snapshot.release_dl.is_none(),
                                                                        false,
                                                                        &p,
                                                                    ) {
                                                                        want_dl_release = Some((ridx, 0));
                                                                    }
                                                                });
                                                            });
                                                            if !rel.assets.is_empty() {
                                                                ui.indent(("rel-assets", ridx), |ui| {
                                                                    for (aidx, asset) in rel.assets.iter().take(5).enumerate() {
                                                                        ui.horizontal(|ui| {
                                                                            ui.add(
                                                                                egui::Label::new(
                                                                                    egui::RichText::new(&asset.name).size(11.0).color(p.text_muted),
                                                                                )
                                                                                .truncate(),
                                                                            );
                                                                            ui.label(egui::RichText::new(format_bytes(asset.size)).size(10.0).color(p.text_dim));
                                                                            if icon_well(ui, "download", "Download this asset", p.accent_strong, &p)
                                                                                && snapshot.release_dl.is_none()
                                                                            {
                                                                                want_dl_release = Some((ridx, aidx));
                                                                            }
                                                                        });
                                                                    }
                                                                });
                                                            }
                                                        }
                                                    }
                                                }
                                            });
                                        });
                                },
                            );

                            // ── Right column: About, License, Contributors ──
                            ui.allocate_ui_with_layout(
                                vec2(right_w, body_h),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    ui.set_max_width(right_w);
                                    ui.set_max_height(body_h);
                                    ScrollArea::vertical()
                                        .id_salt(("gh-modal-right", &snapshot.id))
                                        .max_height(body_h)
                                        .max_width(right_w)
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                            let inner_r = (right_w - 10.0).max(160.0);
                                            ui.set_width(inner_r);
                                            ui.set_max_width(inner_r);
                                            ui.spacing_mut().item_spacing = vec2(6.0, 10.0);

                                            // About
                                            modal_section_card(ui, "info", "About", &p, |ui| {
                                                if let Some(info) = &snapshot.info {
                                                    let desc = if info.description.trim().is_empty() {
                                                        "No description provided."
                                                    } else {
                                                        info.description.as_str()
                                                    };
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(desc)
                                                                .size(11.5)
                                                                .color(p.text_muted),
                                                        )
                                                        .wrap(),
                                                    );
                                                    if let Some(hp) = &info.homepage {
                                                        ui.add_space(4.0);
                                                        if ui
                                                            .add(
                                                                egui::Label::new(
                                                                    egui::RichText::new(hp)
                                                                        .size(11.0)
                                                                        .color(p.accent_strong),
                                                                )
                                                                .truncate()
                                                                .sense(Sense::click()),
                                                            )
                                                            .clicked()
                                                        {
                                                            want_open_url = Some(hp.clone());
                                                        }
                                                    }
                                                    if !info.topics.is_empty() {
                                                        ui.add_space(6.0);
                                                        ui.horizontal_wrapped(|ui| {
                                                            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                                                            for topic in &info.topics {
                                                                paint_small_pill(
                                                                    ui,
                                                                    topic,
                                                                    p.accent_strong,
                                                                    mk::blend(p.bg_card, p.accent, 0.12),
                                                                );
                                                            }
                                                        });
                                                    }
                                                }
                                            });

                                            // License
                                            modal_section_card(ui, "gavel", "License", &p, |ui| {
                                                if let Some(info) = &snapshot.info {
                                                    if let Some(lic) = &info.license_name {
                                                        ui.label(egui::RichText::new(lic).size(12.0).strong().color(p.text));
                                                        if let Some(spdx) = &info.license_spdx {
                                                            ui.label(egui::RichText::new(format!("SPDX: {spdx}")).size(10.5).color(p.text_dim));
                                                        }
                                                    } else {
                                                        ui.label(egui::RichText::new("No license specified").size(11.5).color(p.text_dim));
                                                    }
                                                }
                                            });

                                            // Contributors
                                            modal_section_card(ui, "group", "Contributors", &p, |ui| {
                                                if snapshot.details_loading {
                                                    ui.label(egui::RichText::new("Loading contributors...").size(11.5).color(p.text_muted));
                                                } else if let Some(det) = &snapshot.details {
                                                    if det.contributors.is_empty() {
                                                        ui.label(egui::RichText::new("No contributors found.").size(11.5).color(p.text_dim));
                                                    } else {
                                                        for c in &det.contributors {
                                                            ui.horizontal(|ui| {
                                                                let (ar, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                                                                draw_avatar(ui, ar, &c.avatar_url, 6, proxy.clone(), &p);
                                                                ui.add(
                                                                    egui::Label::new(
                                                                        egui::RichText::new(&c.login).size(11.5).color(p.text),
                                                                    )
                                                                    .truncate(),
                                                                );
                                                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                                    ui.label(
                                                                        egui::RichText::new(format!("{}", c.contributions))
                                                                            .size(10.5)
                                                                            .color(p.text_dim),
                                                                    );
                                                                });
                                                            });
                                                        }
                                                    }
                                                }
                                            });
                                        });
                                },
                            );
                        });
                    });
                });
            });
        });

    if want_close {
        state.gh_modal_repo_id = None;
        release_readme_images(ctx);
    }
    if want_refresh_details {
        trigger_fetch_info(state, cctx, &repo_id);
        trigger_fetch_details(state, cctx, &repo_id);
    }
    if let Some(url) = want_open_url {
        cctx.run(move |app| async move {
            let _ = moonhunt_core::fs_ops::open_external(app, url);
            Ok(String::new())
        });
    }
    if let Some((ridx, aidx)) = want_dl_release {
        start_release_download(state, cctx, &repo_id, ridx, aidx);
    }
}

#[derive(Clone)]
enum BatchChoice {
    SourceArchive {
        key: String,
        branch: String,
        is_tar: bool,
        url: String,
        filename: String,
    },
    ReleaseAsset {
        key: String,
        ridx: usize,
        aidx: usize,
        url: String,
        filename: String,
    },
    ReleaseArchive {
        key: String,
        ridx: usize,
        is_tar: bool,
        url: String,
        filename: String,
    },
}

impl BatchChoice {
    fn key(&self) -> &str {
        match self {
            Self::SourceArchive { key, .. }
            | Self::ReleaseAsset { key, .. }
            | Self::ReleaseArchive { key, .. } => key,
        }
    }
    fn url_filename(self) -> (String, String) {
        match self {
            Self::SourceArchive { url, filename, .. }
            | Self::ReleaseAsset { url, filename, .. }
            | Self::ReleaseArchive { url, filename, .. } => (url, filename),
        }
    }
}

pub(crate) fn batch_checkbox(ui: &mut Ui, checked: bool, indeterminate: bool, p: &tokens::Palette) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
    let hov = resp.hovered();
    let cr = CornerRadius::same(4);
    if checked {
        let fill = if hov {
            mk::blend(p.accent, Color32::WHITE, 0.14)
        } else {
            p.accent
        };
        ui.painter().rect_filled(rect, cr, fill);
        let c = rect.center();
        let pts = [
            pos2(c.x - 4.0, c.y + 0.2),
            pos2(c.x - 1.2, c.y + 3.2),
            pos2(c.x + 4.2, c.y - 2.8),
        ];
        ui.painter().line_segment([pts[0], pts[1]], Stroke::new(1.9, Color32::WHITE));
        ui.painter().line_segment([pts[1], pts[2]], Stroke::new(1.9, Color32::WHITE));
    } else if indeterminate {
        let fill = mk::blend(p.bg_card, p.accent, if hov { 0.42 } else { 0.28 });
        ui.painter().rect_filled(rect, cr, fill);
        ui.painter().rect_stroke(rect, cr, Stroke::new(1.2, p.accent), StrokeKind::Inside);
        let c = rect.center();
        ui.painter().line_segment(
            [pos2(c.x - 4.0, c.y), pos2(c.x + 4.0, c.y)],
            Stroke::new(2.0, Color32::WHITE),
        );
    } else {
        let fill = if hov {
            mk::blend(p.bg_card, p.accent, 0.08)
        } else {
            p.bg_card
        };
        let stroke_col = if hov { p.accent } else { p.border };
        ui.painter().rect_filled(rect, cr, fill);
        ui.painter().rect_stroke(rect, cr, Stroke::new(1.1, stroke_col), StrokeKind::Inside);
    }
    resp.clicked()
}

pub fn show_batch_download_modal(state: &mut UiState, ctx: &egui::Context, cctx: &Ctx) {
    let Some(repo_id) = state.gh_batch_modal_repo_id.clone() else {
        return;
    };
    let Some(snapshot) = state.github_repos.iter().find(|r| r.id == repo_id).cloned() else {
        state.gh_batch_modal_repo_id = None;
        return;
    };

    let p = mk::pal();
    let screen = ctx.content_rect();
    let mut want_close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut want_download = false;

    let mw = (screen.width() - 80.0).clamp(440.0, 560.0);
    let mh = (screen.height() - 80.0).clamp(340.0, 520.0);

    // Build all selectable choices for this repository (Source branches + Release assets/zips).
    let mut all_choices: Vec<BatchChoice> = Vec::new();
    let mut branches_ordered: Vec<String> = Vec::new();
    if let Some(info) = &snapshot.info {
        if !snapshot.selected_branch.is_empty() {
            branches_ordered.push(snapshot.selected_branch.clone());
        }
        for b in &info.branches {
            if !branches_ordered.contains(b) {
                branches_ordered.push(b.clone());
            }
        }
        if branches_ordered.is_empty() && !info.default_branch.is_empty() {
            branches_ordered.push(info.default_branch.clone());
        }
        for b in &branches_ordered {
            let safe_b: String = b
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
                .collect();
            all_choices.push(BatchChoice::SourceArchive {
                key: format!("src:{b}:zip"),
                branch: b.clone(),
                is_tar: false,
                url: format!(
                    "https://github.com/{}/{}/archive/refs/heads/{}.zip",
                    snapshot.owner, snapshot.repo, b
                ),
                filename: format!("{}-{}.zip", snapshot.repo, safe_b),
            });
            all_choices.push(BatchChoice::SourceArchive {
                key: format!("src:{b}:tar"),
                branch: b.clone(),
                is_tar: true,
                url: format!(
                    "https://github.com/{}/{}/archive/refs/heads/{}.tar.gz",
                    snapshot.owner, snapshot.repo, b
                ),
                filename: format!("{}-{}.tar.gz", snapshot.repo, safe_b),
            });
        }
        for (ridx, rel) in info.releases.iter().enumerate() {
            for (aidx, asset) in rel.assets.iter().enumerate() {
                all_choices.push(BatchChoice::ReleaseAsset {
                    key: format!("rel:{ridx}:asset:{aidx}"),
                    ridx,
                    aidx,
                    url: asset.download_url.clone(),
                    filename: asset.name.clone(),
                });
            }
            let safe_tag: String = rel
                .tag_name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
                .collect();
            all_choices.push(BatchChoice::ReleaseArchive {
                key: format!("rel:{ridx}:zip"),
                ridx,
                is_tar: false,
                url: rel.zipball_url.clone(),
                filename: format!("{}-{}.zip", snapshot.repo, safe_tag),
            });
            let tar_url = if rel.tarball_url.is_empty() {
                format!(
                    "https://github.com/{}/{}/archive/refs/tags/{}.tar.gz",
                    snapshot.owner, snapshot.repo, rel.tag_name
                )
            } else {
                rel.tarball_url.clone()
            };
            all_choices.push(BatchChoice::ReleaseArchive {
                key: format!("rel:{ridx}:tar"),
                ridx,
                is_tar: true,
                url: tar_url,
                filename: format!("{}-{}.tar.gz", snapshot.repo, safe_tag),
            });
        }
    }

    let selected_count = all_choices
        .iter()
        .filter(|c| state.gh_batch_checked.contains(c.key()))
        .count();

    let modal_rect = Rect::from_center_size(screen.center(), vec2(mw, mh));

    egui::Area::new(egui::Id::unique("gh-batch-modal"))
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

                    // Header
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
                        ui.painter().rect_filled(
                            ir,
                            CornerRadius::same(8),
                            mk::blend(p.bg_card, p.accent, 0.16),
                        );
                        mi::paint_centered(ui.painter(), ir.center(), "checklist", 17.0, p.accent_strong);
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing = vec2(4.0, 1.0);
                            ui.label(
                                egui::RichText::new(format!("{}/{}", snapshot.owner, snapshot.repo))
                                    .size(15.0)
                                    .strong()
                                    .color(p.text),
                            );
                            ui.label(
                                egui::RichText::new("Select versions & source code to download")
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

                    // Quick actions bar
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !all_choices.is_empty(),
                                egui::Button::new(egui::RichText::new("Select All").size(11.5))
                                    .fill(p.bg_card)
                                    .stroke(Stroke::new(1.0, p.border))
                                    .corner_radius(CornerRadius::same(7)),
                            )
                            .clicked()
                        {
                            for c in &all_choices {
                                state.gh_batch_checked.insert(c.key().to_owned());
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
                            state.gh_batch_checked.clear();
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            paint_small_pill(
                                ui,
                                &format!("{selected_count} selected"),
                                if selected_count > 0 { p.accent_strong } else { p.text_muted },
                                mk::blend(p.bg_card, p.accent, if selected_count > 0 { 0.14 } else { 0.04 }),
                            );
                        });
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // Body
                    let body_h = (mh - 180.0).max(120.0);
                    ScrollArea::vertical()
                        .id_salt(("gh-batch-scroll", &snapshot.id))
                        .max_height(body_h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            if let Some(info) = &snapshot.info {
                                // Source Code branches (.zip and .tar.gz)
                                modal_section_card(ui, "folder_zip", "Source Code", &p, |ui| {
                                    for b in &branches_ordered {
                                        for (fmt_key, fmt_badge) in [("zip", "ZIP"), ("tar", "TAR.GZ")] {
                                            let key = format!("src:{b}:{fmt_key}");
                                            let checked = state.gh_batch_checked.contains(&key);
                                            ui.horizontal(|ui| {
                                                let mut toggle = batch_checkbox(ui, checked, false, &p);
                                                let lbl = format!("Source ({b})");
                                                if ui
                                                    .add(
                                                        egui::Label::new(
                                                            egui::RichText::new(lbl).size(12.5).color(p.text),
                                                        )
                                                        .sense(Sense::click()),
                                                    )
                                                    .clicked()
                                                {
                                                    toggle = true;
                                                }
                                                if toggle {
                                                    if checked {
                                                        state.gh_batch_checked.remove(&key);
                                                    } else {
                                                        state.gh_batch_checked.insert(key.clone());
                                                    }
                                                }
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        paint_small_pill(
                                                            ui,
                                                            fmt_badge,
                                                            p.accent_strong,
                                                            mk::blend(p.bg_card, p.accent, 0.14),
                                                        );
                                                    },
                                                );
                                            });
                                        }
                                    }
                                });

                                // Releases
                                modal_section_card(ui, "new_releases", "Releases", &p, |ui| {
                                    if info.releases.is_empty() {
                                        ui.label(
                                            egui::RichText::new("No releases published for this repository.")
                                                .size(12.0)
                                                .color(p.text_muted),
                                        );
                                    } else {
                                        for (ridx, rel) in info.releases.iter().enumerate() {
                                            let mut rel_keys: Vec<String> = (0..rel.assets.len())
                                                .map(|aidx| format!("rel:{ridx}:asset:{aidx}"))
                                                .collect();
                                            rel_keys.push(format!("rel:{ridx}:zip"));
                                            rel_keys.push(format!("rel:{ridx}:tar"));
                                            let all_checked = !rel_keys.is_empty()
                                                && rel_keys.iter().all(|k| state.gh_batch_checked.contains(k));
                                            let any_checked =
                                                rel_keys.iter().any(|k| state.gh_batch_checked.contains(k));
                                            let mut toggle_release = false;

                                            ui.horizontal(|ui| {
                                                if batch_checkbox(
                                                    ui,
                                                    all_checked,
                                                    any_checked && !all_checked,
                                                    &p,
                                                ) {
                                                    toggle_release = true;
                                                }
                                                if ui
                                                    .add(
                                                        egui::Label::new(
                                                            egui::RichText::new(&rel.tag_name)
                                                                .size(12.5)
                                                                .strong()
                                                                .color(p.text),
                                                        )
                                                        .sense(Sense::click()),
                                                    )
                                                    .clicked()
                                                {
                                                    toggle_release = true;
                                                }
                                                if toggle_release {
                                                    if all_checked {
                                                        for k in &rel_keys {
                                                            state.gh_batch_checked.remove(k);
                                                        }
                                                    } else {
                                                        for k in &rel_keys {
                                                            state.gh_batch_checked.insert(k.clone());
                                                        }
                                                    }
                                                }
                                                if !rel.name.is_empty() && rel.name != rel.tag_name {
                                                    ui.label(
                                                        egui::RichText::new(&rel.name)
                                                            .size(11.5)
                                                            .color(p.text_muted),
                                                    );
                                                }
                                                if ridx == 0 {
                                                    paint_small_pill(
                                                        ui,
                                                        "Latest",
                                                        p.status_complete,
                                                        mk::blend(p.bg_card, p.status_complete, 0.16),
                                                    );
                                                }
                                                if rel.prerelease {
                                                    paint_small_pill(
                                                        ui,
                                                        "Pre-release",
                                                        p.accent_strong,
                                                        mk::blend(p.bg_card, p.accent, 0.16),
                                                    );
                                                }
                                            });

                                            for (aidx, asset) in rel.assets.iter().enumerate() {
                                                let key = format!("rel:{ridx}:asset:{aidx}");
                                                let checked = state.gh_batch_checked.contains(&key);
                                                ui.horizontal(|ui| {
                                                    ui.add_space(14.0);
                                                    let mut toggle = batch_checkbox(ui, checked, false, &p);
                                                    if ui
                                                        .add(
                                                            egui::Label::new(
                                                                egui::RichText::new(&asset.name)
                                                                    .size(12.0)
                                                                    .color(p.text),
                                                            )
                                                            .sense(Sense::click()),
                                                        )
                                                        .clicked()
                                                    {
                                                        toggle = true;
                                                    }
                                                    if toggle {
                                                        if checked {
                                                            state.gh_batch_checked.remove(&key);
                                                        } else {
                                                            state.gh_batch_checked.insert(key.clone());
                                                        }
                                                    }
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(egui::Align::Center),
                                                        |ui| {
                                                            if asset.size > 0 {
                                                                ui.label(
                                                                    egui::RichText::new(fmt_bytes(asset.size))
                                                                        .size(11.0)
                                                                        .color(p.text_muted),
                                                                );
                                                            }
                                                        },
                                                    );
                                                });
                                            }

                                            // Release source archives (.zip and .tar.gz)
                                            for (fmt_key, fmt_lbl) in [
                                                ("zip", "Source code (zip)"),
                                                ("tar", "Source code (tar.gz)"),
                                            ] {
                                                let zkey = format!("rel:{ridx}:{fmt_key}");
                                                let zchecked = state.gh_batch_checked.contains(&zkey);
                                                ui.horizontal(|ui| {
                                                    ui.add_space(14.0);
                                                    let mut toggle = batch_checkbox(ui, zchecked, false, &p);
                                                    if ui
                                                        .add(
                                                            egui::Label::new(
                                                                egui::RichText::new(fmt_lbl)
                                                                    .size(12.0)
                                                                    .color(p.text_muted),
                                                            )
                                                            .sense(Sense::click()),
                                                        )
                                                        .clicked()
                                                    {
                                                        toggle = true;
                                                    }
                                                    if toggle {
                                                        if zchecked {
                                                            state.gh_batch_checked.remove(&zkey);
                                                        } else {
                                                            state.gh_batch_checked.insert(zkey.clone());
                                                        }
                                                    }
                                                });
                                            }

                                            if ridx + 1 < info.releases.len() {
                                                ui.add_space(4.0);
                                            }
                                        }
                                    }
                                });
                            } else {
                                ui.centered_and_justified(|ui| {
                                    ui.label(
                                        egui::RichText::new(if snapshot.loading {
                                            "Loading repository versions..."
                                        } else {
                                            "Repository metadata not loaded yet."
                                        })
                                        .size(12.5)
                                        .color(p.text_muted),
                                    );
                                });
                            }
                        });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(8.0);

                    // Footer
                    ui.horizontal(|ui| {
                        let hint = if selected_count > 1 {
                            format!(
                                "Queued separately in group \"{}/{}\"",
                                snapshot.owner, snapshot.repo
                            )
                        } else if selected_count == 1 {
                            "Downloads directly on the repository card".to_owned()
                        } else {
                            "Check one or more items to download".to_owned()
                        };
                        ui.label(egui::RichText::new(hint).size(11.0).color(p.text_muted));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let dl_btn = egui::Button::new(
                                egui::RichText::new("Download")
                                    .size(12.5)
                                    .strong()
                                    .color(if selected_count > 0 { Color32::WHITE } else { p.text_muted }),
                            )
                            .min_size(vec2(92.0, 30.0))
                            .fill(if selected_count > 0 { p.accent } else { p.bg_card })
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
        let picked: Vec<BatchChoice> = all_choices
            .into_iter()
            .filter(|c| state.gh_batch_checked.contains(c.key()))
            .collect();
        if picked.len() == 1 {
            match picked.into_iter().next().unwrap() {
                BatchChoice::SourceArchive {
                    branch,
                    is_tar: false,
                    ..
                } => {
                    if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) {
                        card.selected_branch = branch;
                    }
                    start_source_download(state, cctx, &repo_id);
                }
                BatchChoice::SourceArchive {
                    branch,
                    is_tar: true,
                    url,
                    filename,
                    ..
                } => {
                    let save_dir = if snapshot.save_dir.trim().is_empty() {
                        state.settings.download_location.clone()
                    } else {
                        snapshot.save_dir.clone()
                    };
                    let proxy = proxy_url_from_settings(&state.settings);
                    let mut started = false;
                    if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) {
                        if card.source_dl.is_none() {
                            card.source_dl = Some(InCardDownload {
                                downloaded: 0,
                                total: 0,
                                progress: -1.0,
                                speed: 0,
                                total_hint: 0,
                                paused: false,
                            });
                            started = true;
                        }
                    }
                    if started {
                        let id = repo_id.clone();
                        let label = format!("Source ({branch}) tar.gz");
                        cctx.run(move |app| async move {
                            moonhunt_core::github::download_file_with_progress(
                                app,
                                id,
                                "source".to_string(),
                                label,
                                url,
                                save_dir,
                                filename,
                                proxy,
                            )
                            .await
                        });
                    }
                }
                BatchChoice::ReleaseAsset { ridx, aidx, .. } => {
                    start_release_download(state, cctx, &repo_id, ridx, aidx);
                }
                BatchChoice::ReleaseArchive {
                    ridx,
                    is_tar: false,
                    ..
                } => {
                    start_release_download(state, cctx, &repo_id, ridx, usize::MAX);
                }
                BatchChoice::ReleaseArchive {
                    is_tar: true,
                    url,
                    filename,
                    ..
                } => {
                    let save_dir = if snapshot.save_dir.trim().is_empty() {
                        state.settings.download_location.clone()
                    } else {
                        snapshot.save_dir.clone()
                    };
                    let proxy = proxy_url_from_settings(&state.settings);
                    if let Some(card) = state.github_repos.iter_mut().find(|r| r.id == repo_id) {
                        card.release_dl = Some(InCardDownload {
                            downloaded: 0,
                            total: 0,
                            progress: -1.0,
                            speed: 0,
                            total_hint: 0,
                            paused: false,
                        });
                    }
                    let id = repo_id.clone();
                    let label = filename.clone();
                    cctx.run(move |app| async move {
                        moonhunt_core::github::download_file_with_progress(
                            app,
                            id,
                            "release".to_string(),
                            label,
                            url,
                            save_dir,
                            filename,
                            proxy,
                        )
                        .await
                    });
                }
            }
        } else if picked.len() > 1 {
            let group_name = format!("{}/{}", snapshot.owner, snapshot.repo);
            let group_id = state
                .groups
                .iter()
                .find(|g| g.name == group_name)
                .map(|g| g.id.clone())
                .unwrap_or_else(|| state.group_create(&group_name, "#ff7043", Vec::new()));
            let save_dir = if snapshot.save_dir.trim().is_empty() {
                None
            } else {
                Some(snapshot.save_dir.clone())
            };
            let count = picked.len();
            for item in picked {
                let (url, filename) = item.url_filename();
                let group = group_id.clone();
                let dir = save_dir.clone();
                cctx.emit("grp-pending-add", move |app| async move {
                    let resp = moonhunt_core::aria2::add_download(
                        app,
                        url,
                        Some(filename),
                        Some(1),
                        dir,
                        None,
                        None,
                        None,
                        None,
                    )
                    .await?;
                    let gid = serde_json::from_str::<serde_json::Value>(&resp)
                        .ok()
                        .and_then(|v| v.get("gid").and_then(|g| g.as_str()).map(str::to_owned))
                        .unwrap_or_default();
                    Ok(serde_json::json!({ "group": group, "gid": gid }))
                });
            }
            state.toast(true, format!("Queued {count} downloads in group \"{group_name}\""));
        }
        want_close = true;
    }

    if want_close {
        state.gh_batch_modal_repo_id = None;
        state.gh_batch_checked.clear();
    }
}

fn modal_section_card(
    ui: &mut Ui,
    icon: &str,
    title: &str,
    p: &tokens::Palette,
    content: impl FnOnce(&mut Ui),
) {
    Frame::new()
        .fill(mk::blend(p.bg_card, p.bg_surface, 0.5))
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                mi::paint_centered(ui.painter(), ir.center(), icon, 15.0, p.accent_strong);
                ui.label(
                    egui::RichText::new(title)
                        .size(12.5)
                        .strong()
                        .color(p.text),
                );
            });
            content(ui);
        });
}

fn modal_collapsible_card(
    ui: &mut Ui,
    icon: &str,
    title: &str,
    open: &mut bool,
    p: &tokens::Palette,
    content: impl FnOnce(&mut Ui),
) {
    Frame::new()
        .fill(mk::blend(p.bg_card, p.bg_surface, 0.5))
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            let hdr = ui
                .horizontal(|ui| {
                    let (cr, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
                    mi::paint_centered(
                        ui.painter(),
                        cr.center(),
                        if *open { "expand_more" } else { "chevron_right" },
                        16.0,
                        p.text_muted,
                    );
                    let (ir, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
                    mi::paint_centered(ui.painter(), ir.center(), icon, 15.0, p.accent_strong);
                    ui.label(
                        egui::RichText::new(title)
                            .size(12.5)
                            .strong()
                            .color(p.text),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(if *open { "Click to collapse" } else { "Click to expand" })
                                .size(10.0)
                                .color(p.text_dim),
                        );
                    });
                })
                .response;
            if ui
                .interact(hdr.rect, ui.make_persistent_id(("gh-coll", title)), Sense::click())
                .clicked()
            {
                *open = !*open;
            }
            if *open {
                content(ui);
            }
        });
}

/// Expanding accent ripple from the pointer when a GitHub repo card is pressed
/// (matches `card_ripple` in `downloads.rs`).
pub(crate) fn history_hover_tooltip(
    ui: &Ui,
    resp: egui::Response,
    salt: impl std::hash::Hash + std::fmt::Debug,
    filename: &str,
    can_open_folder: bool,
) {
    let id = egui::Id::unique(("hist-hov-t", salt));
    let hovered = resp.hovered();
    let tip = if hovered {
        let now = ui.input(|i| i.time);
        let start = ui.data_mut(|d| *d.get_temp_mut_or(id, now));
        let elapsed = now - start;
        let full = crate::rtl::visual(filename);
        if elapsed < 2.0 {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(120));
            full
        } else if can_open_folder {
            format!("{full} - Double click to open the folder")
        } else {
            full
        }
    } else {
        ui.data_mut(|d| d.remove::<f64>(id));
        crate::rtl::visual(filename)
    };
    resp.on_hover_text(tip);
}

pub(crate) fn gh_card_ripple(
    ui: &Ui,
    repo_id: &str,
    rect: Rect,
    resp: &egui::Response,
    accent: Color32,
) {
    if ui.style().animation_time <= 0.0 {
        return;
    }
    const RIPPLE_SECS: f64 = 0.5;
    let now = ui.input(|i| i.time);
    let id = egui::Id::unique(("gh-card-ripple", repo_id));
    let mut anim = ui.data(|d| d.get_temp::<(egui::Pos2, f64, bool)>(id));
    let down = resp.is_pointer_button_down_on();
    let was_down = anim.map(|a| a.2).unwrap_or(false);
    if down && !was_down {
        let origin = ui
            .ctx()
            .pointer_interact_pos()
            .map(|q| q.clamp(rect.min, rect.max))
            .unwrap_or_else(|| rect.center());
        anim = Some((origin, now, true));
        ui.data_mut(|d| d.insert_temp(id, (origin, now, true)));
    } else if !down && was_down {
        if let Some(a) = anim {
            ui.data_mut(|d| d.insert_temp(id, (a.0, a.1, false)));
        }
    }
    if let Some((origin, start, _)) = anim {
        let age = now - start;
        if (0.0..RIPPLE_SECS).contains(&age) {
            let k = (age / RIPPLE_SECS) as f32;
            let radius = (rect.width().max(rect.height()) * 0.9).max(1.0) * k;
            let alpha = (0.20 * (1.0 - k) * 255.0) as u8;
            ui.painter().with_clip_rect(rect).circle_filled(
                origin,
                radius,
                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), alpha),
            );
            ui.ctx().request_repaint();
        } else if age >= RIPPLE_SECS {
            ui.data_mut(|d| d.remove::<(egui::Pos2, f64, bool)>(id));
        }
    }
}

// ── GitHub-style Markdown README Renderer ────────────────────────────────

struct ReadmeCtx<'a> {
    owner: &'a str,
    repo: &'a str,
    branch: &'a str,
    info: Option<&'a GitHubRepoInfo>,
    proxy: Option<&'a str>,
}

enum ReadmeImgEntry {
    Loading,
    Ready(ColorImage),
    Uploaded,
    Failed,
}

static README_IMG_CACHE: OnceLock<Mutex<HashMap<String, ReadmeImgEntry>>> = OnceLock::new();

fn readme_img_cache() -> &'static Mutex<HashMap<String, ReadmeImgEntry>> {
    README_IMG_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn release_readme_images(ctx: &egui::Context) {
    let list_id = egui::Id::unique("gh-readme-img-ids");
    let ids = ctx.data_mut(|d| {
        let ids = d.get_temp::<Vec<egui::Id>>(list_id).unwrap_or_default();
        for id in &ids {
            d.remove::<TextureHandle>(*id);
        }
        d.remove::<Vec<egui::Id>>(list_id);
        ids
    });
    if !ids.is_empty() {
        let mut map = readme_img_cache().lock().unwrap_or_else(|e| e.into_inner());
        map.clear();
    }
}

fn resolve_readme_url(raw_url: &str, ctx: &ReadmeCtx<'_>) -> String {
    let u = raw_url.trim();
    if u.starts_with("http://") || u.starts_with("https://") {
        // Convert GitHub blob URLs to raw URLs so images actually download
        if let Some(rest) = u.strip_prefix("https://github.com/") {
            if let Some((left, right)) = rest.split_once("/blob/") {
                return format!("https://raw.githubusercontent.com/{left}/{right}");
            }
        }
        return u.to_string();
    }
    let rel = u.trim_start_matches("./").trim_start_matches('/');
    format!(
        "https://raw.githubusercontent.com/{}/{}/{}/{}",
        ctx.owner, ctx.repo, ctx.branch, rel
    )
}

fn is_badge_or_svg_url(url: &str) -> bool {
    let low = url.to_ascii_lowercase();
    low.contains("img.shields.io")
        || low.contains("shields.io/")
        || low.contains("badgen.net")
        || low.contains("forthebadge.com")
        || low.ends_with(".svg")
        || low.contains(".svg?")
}

fn live_badge_label(url: &str, alt: &str, info: Option<&GitHubRepoInfo>) -> Option<(String, Color32)> {
    let low = url.to_ascii_lowercase();
    if let Some(info) = info {
        if low.contains("github/stars") {
            return Some((format!("Stars {}", format_count(info.stars)), Color32::from_rgb(0xfb, 0xbf, 0x24)));
        }
        if low.contains("github/forks") {
            return Some((format!("Forks {}", format_count(info.forks)), Color32::from_rgb(0x38, 0xbd, 0xf8)));
        }
        if low.contains("github/watchers") {
            return Some((format!("Watchers {}", format_count(info.watchers)), Color32::from_rgb(0x38, 0xbd, 0xf8)));
        }
        if low.contains("github/license") {
            if let Some(spdx) = info.license_spdx.as_deref().or(info.license_name.as_deref()) {
                return Some((format!("License: {spdx}"), Color32::from_rgb(0x10, 0xb9, 0x81)));
            }
        }
        if low.contains("github/v/release") || low.contains("github/release") {
            if let Some(rel) = info.releases.first() {
                return Some((format!("Release {}", rel.tag_name), Color32::from_rgb(0x10, 0xb9, 0x81)));
            }
        }
        if low.contains("github/downloads") {
            let total_dl: u64 = info
                .releases
                .iter()
                .flat_map(|r| r.assets.iter())
                .map(|a| a.download_count)
                .sum();
            return Some((
                format!("Downloads {}", format_count(total_dl)),
                Color32::from_rgb(0x10, 0xb9, 0x81),
            ));
        }
    }
    // Parse static shields.io badge URL: https://img.shields.io/badge/LABEL-MSG-COLOR
    if let Some(pos) = low.find("/badge/") {
        let rest = &url[pos + 7..];
        let path_part = rest.split('?').next().unwrap_or(rest);
        let parts: Vec<&str> = path_part.split('-').collect();
        if parts.len() >= 2 {
            let decode = |s: &str| {
                let mut bytes = Vec::with_capacity(s.len());
                let raw = s.as_bytes();
                let mut idx = 0usize;
                while idx < raw.len() {
                    if raw[idx] == b'%' && idx + 2 < raw.len() {
                        if let Ok(hex) = std::str::from_utf8(&raw[idx + 1..idx + 3]) {
                            if let Ok(b) = u8::from_str_radix(hex, 16) {
                                bytes.push(b);
                                idx += 3;
                                continue;
                            }
                        }
                    }
                    bytes.push(if raw[idx] == b'_' { b' ' } else { raw[idx] });
                    idx += 1;
                }
                String::from_utf8_lossy(&bytes).into_owned()
            };
            let lbl = decode(parts[0]);
            let msg = decode(parts[1]);
            if !lbl.is_empty() && !msg.is_empty() {
                return Some((format!("{lbl}: {msg}"), Color32::from_rgb(0x38, 0xbd, 0xf8)));
            }
        }
    }
    let clean = alt.trim();
    if clean.is_empty() || clean.eq_ignore_ascii_case("badge") {
        None
    } else {
        Some((clean.to_string(), Color32::from_rgb(0x94, 0xa3, 0xb8)))
    }
}

fn draw_readme_image(
    ui: &mut Ui,
    url: &str,
    alt: &str,
    rctx: &ReadmeCtx<'_>,
    p: &tokens::Palette,
    open_url: &mut Option<String>,
) {
    let resolved = resolve_readme_url(url, rctx);
    let ctx = ui.ctx().clone();
    let tex_id = egui::Id::unique(("gh-readme-img", &resolved));

    if let Some(tex) = ctx.data_mut(|d| d.get_temp::<TextureHandle>(tex_id)) {
        let sz = tex.size_vec2();
        if sz.x > 0.0 && sz.y > 0.0 {
            let max_w = ui.available_width().max(120.0);
            let max_h = 240.0;
            let scale = (max_w / sz.x).min(max_h / sz.y).min(1.0);
            let draw_sz = vec2((sz.x * scale).max(24.0), (sz.y * scale).max(24.0));
            let (rect, resp) = ui.allocate_exact_size(draw_sz, Sense::click());
            ui.painter().image(
                tex.id(),
                rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(8),
                Stroke::new(1.0, Color32::from_white_alpha(20)),
                StrokeKind::Inside,
            );
            if resp.clicked() {
                *open_url = Some(resolved.clone());
            }
            if !alt.trim().is_empty() {
                resp.on_hover_text(alt);
            }
        }
        return;
    }

    enum Act {
        Spawn,
        Upload(ColorImage),
        Failed,
        Loading,
    }
    let act = {
        let mut map = readme_img_cache().lock().unwrap_or_else(|e| e.into_inner());
        if matches!(map.get(&resolved), Some(ReadmeImgEntry::Ready(_))) {
            if let Some(ReadmeImgEntry::Ready(img)) = map.insert(resolved.clone(), ReadmeImgEntry::Uploaded) {
                Act::Upload(img)
            } else {
                Act::Loading
            }
        } else {
            match map.get(&resolved) {
                None => {
                    map.insert(resolved.clone(), ReadmeImgEntry::Loading);
                    Act::Spawn
                }
                Some(ReadmeImgEntry::Loading) | Some(ReadmeImgEntry::Uploaded) => Act::Loading,
                Some(ReadmeImgEntry::Failed) => Act::Failed,
                Some(ReadmeImgEntry::Ready(_)) => unreachable!(),
            }
        }
    };

    match act {
        Act::Upload(img) => {
            let tex = ctx.load_texture(
                format!("gh-ri-{resolved}"),
                img,
                egui::TextureOptions::LINEAR,
            );
            let list_id = egui::Id::unique("gh-readme-img-ids");
            ctx.data_mut(|d| {
                d.insert_temp(tex_id, tex);
                let mut ids = d.get_temp::<Vec<egui::Id>>(list_id).unwrap_or_default();
                if !ids.contains(&tex_id) {
                    ids.push(tex_id);
                }
                d.insert_temp(list_id, ids);
            });
            ctx.request_repaint();
        }
        Act::Spawn => {
            let url_bg = resolved.clone();
            let proxy_bg = rctx.proxy.map(str::to_owned);
            let ctx_bg = ctx.clone();
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                let entry = rt
                    .ok()
                    .and_then(|rt| {
                        rt.block_on(moonhunt_core::github::fetch_avatar_bytes(
                            &url_bg,
                            proxy_bg.as_deref(),
                        ))
                        .ok()
                    })
                    .and_then(|bytes| decode_readme_raster(&bytes))
                    .map(ReadmeImgEntry::Ready)
                    .unwrap_or(ReadmeImgEntry::Failed);
                {
                    let mut map = readme_img_cache().lock().unwrap_or_else(|e| e.into_inner());
                    map.insert(url_bg, entry);
                }
                ctx_bg.request_repaint();
            });
        }
        Act::Loading => {
            let lbl = if alt.trim().is_empty() {
                "Loading image..."
            } else {
                alt.trim()
            };
            ui.label(egui::RichText::new(lbl).size(10.5).color(p.text_dim));
        }
        Act::Failed => {
            if !alt.trim().is_empty() {
                paint_small_pill(ui, alt.trim(), p.text_muted, p.hover_veil);
            }
        }
    }
}

fn decode_readme_raster(bytes: &[u8]) -> Option<ColorImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let max_dim = 480u32;
    let rgba = if w > max_dim || h > max_dim {
        img.resize(max_dim, max_dim, image::imageops::FilterType::Triangle)
            .to_rgba8()
    } else {
        img.to_rgba8()
    };
    let (rw, rh) = (rgba.width(), rgba.height());
    Some(ColorImage::from_rgba_unmultiplied(
        [rw as usize, rh as usize],
        &rgba.into_raw(),
    ))
}

fn render_github_markdown(
    ui: &mut Ui,
    raw: &str,
    rctx: &ReadmeCtx<'_>,
    p: &tokens::Palette,
    open_url: &mut Option<String>,
) {
    // Cap extremely huge READMEs so layout stays snappy.
    let md = if raw.len() > 24_000 {
        let mut cut = 24_000;
        while !raw.is_char_boundary(cut) && cut > 0 {
            cut -= 1;
        }
        &raw[..cut]
    } else {
        raw
    };

    let lines: Vec<&str> = md.lines().collect();
    let mut i = 0usize;

    ui.spacing_mut().item_spacing = vec2(4.0, 5.0);

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        // Blank line -> small paragraph gap.
        if trimmed.is_empty() {
            ui.add_space(4.0);
            i += 1;
            continue;
        }

        // Skip HTML comments <!-- ... -->
        if trimmed.starts_with("<!--") {
            while i < lines.len() && !lines[i].contains("-->") {
                i += 1;
            }
            i += 1;
            continue;
        }

        // Fenced code block (``` or ~~~)
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fence = if trimmed.starts_with("```") { "```" } else { "~~~" };
            let lang = trimmed[3..].trim();
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() && !lines[i].trim().starts_with(fence) {
                code_lines.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            let code_text = code_lines.join("\n");
            Frame::new()
                .fill(p.bg_primary)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(12, 9))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if !lang.is_empty() {
                        ui.label(
                            egui::RichText::new(lang)
                                .size(9.5)
                                .strong()
                                .color(p.text_dim),
                        );
                        ui.add_space(2.0);
                    }
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(code_text)
                                .font(FontId::monospace(11.0))
                                .color(p.text),
                        )
                        .wrap(),
                    );
                });
            ui.add_space(3.0);
            continue;
        }

        // Horizontal rule
        if is_hr(trimmed) {
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::same(0), p.border);
            ui.add_space(4.0);
            i += 1;
            continue;
        }

        // ATX Headings (# .. ######)
        if let Some((level, heading)) = parse_atx_heading(trimmed) {
            render_heading(ui, level, &strip_simple_html(heading), p);
            i += 1;
            continue;
        }

        // HTML Heading (<h1 ...>Title</h1>)
        if let Some((level, heading)) = parse_html_heading(trimmed) {
            render_heading(ui, level, &strip_simple_html(&heading), p);
            i += 1;
            continue;
        }

        // Markdown table (| a | b | followed by | --- | --- |)
        if trimmed.starts_with('|')
            && i + 1 < lines.len()
            && is_table_sep(lines[i + 1].trim())
        {
            let headers = split_table_row(trimmed);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() && lines[i].trim().starts_with('|') {
                rows.push(split_table_row(lines[i].trim()));
                i += 1;
            }
            render_md_table(ui, &headers, &rows, p);
            ui.add_space(4.0);
            continue;
        }

        // Blockquote (> ...)
        if trimmed.starts_with('>') {
            let mut quote_lines = Vec::new();
            while i < lines.len() && lines[i].trim().starts_with('>') {
                let q = lines[i].trim().strip_prefix('>').unwrap_or("").trim_start();
                quote_lines.push(q);
                i += 1;
            }
            let qtext = strip_simple_html(&quote_lines.join(" "));
            let resp = ui
                .horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.vertical(|ui| {
                        render_inline_md(ui, &qtext, 11.5, p.text_dim, rctx.info, p, open_url);
                    });
                })
                .response;
            let bar = Rect::from_min_max(
                pos2(resp.rect.min.x + 1.0, resp.rect.min.y + 1.0),
                pos2(resp.rect.min.x + 4.0, resp.rect.max.y - 1.0),
            );
            ui.painter()
                .rect_filled(bar, CornerRadius::same(2), p.accent.gamma_multiply(0.65));
            ui.add_space(2.0);
            continue;
        }

        // Unordered list (- , * , + ) or task list (- [x] , - [ ] )
        if let Some((indent, item)) = parse_unordered_item(line) {
            let (task, rest) = if let Some(r) = item.strip_prefix("[x] ").or_else(|| item.strip_prefix("[X] ")) {
                (Some(true), r)
            } else if let Some(r) = item.strip_prefix("[ ] ") {
                (Some(false), r)
            } else {
                (None, item)
            };
            ui.horizontal_top(|ui| {
                ui.add_space(8.0 + (indent as f32 * 8.0).min(24.0));
                if let Some(checked) = task {
                    let (ir, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
                    mi::paint_centered(
                        ui.painter(),
                        ir.center(),
                        if checked { "check_box" } else { "check_box_outline_blank" },
                        13.0,
                        if checked { p.status_complete } else { p.text_dim },
                    );
                } else {
                    ui.label(egui::RichText::new("•").size(12.0).color(p.accent_strong));
                }
                ui.vertical(|ui| {
                    render_inline_md(ui, &strip_simple_html(rest), 11.5, p.text_muted, rctx.info, p, open_url);
                });
            });
            i += 1;
            continue;
        }

        // Ordered list (1. , 2. )
        if let Some((num, rest)) = parse_ordered_item(trimmed) {
            ui.horizontal_top(|ui| {
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(format!("{num}."))
                        .size(11.5)
                        .strong()
                        .color(p.text_dim),
                );
                ui.vertical(|ui| {
                    render_inline_md(ui, &strip_simple_html(rest), 11.5, p.text_muted, rctx.info, p, open_url);
                });
            });
            i += 1;
            continue;
        }

        // Pure HTML wrapper line like <div align="center"> or </p> -> skip if empty after stripping
        let cleaned = strip_simple_html(trimmed);
        if cleaned.trim().is_empty() {
            i += 1;
            continue;
        }

        // Image / badge-only line: coalesce consecutive badge lines so they wrap horizontally.
        let imgs = extract_images(&cleaned);
        if !imgs.is_empty() && is_image_only_line(&cleaned) {
            let all_badges = imgs.iter().all(|(_, u, _)| is_badge_or_svg_url(u));
            if all_badges {
                let mut all_badge_items = imgs;
                i += 1;
                while i < lines.len() {
                    let nxt = strip_simple_html(lines[i].trim());
                    if nxt.trim().is_empty() {
                        i += 1;
                        continue;
                    }
                    let nxt_imgs = extract_images(&nxt);
                    if !nxt_imgs.is_empty()
                        && is_image_only_line(&nxt)
                        && nxt_imgs.iter().all(|(_, u, _)| is_badge_or_svg_url(u))
                    {
                        all_badge_items.extend(nxt_imgs);
                        i += 1;
                    } else {
                        break;
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
                    for (alt, u, link) in all_badge_items {
                        if let Some((lbl, col)) = live_badge_label(&u, &alt, rctx.info) {
                            let bg = mk::blend(p.bg_card, col, 0.14);
                            if let Some(href) = link {
                                let font = FontId::new(10.0, tokens::typography::semibold_family());
                                let tw = ui.painter().layout_no_wrap(lbl.clone(), font.clone(), col).size().x;
                                let (rect, resp) = ui.allocate_exact_size(vec2(tw + 12.0, 18.0), Sense::click());
                                ui.painter().rect_filled(rect, CornerRadius::same(99), bg);
                                ui.painter().text(rect.center(), Align2::CENTER_CENTER, &lbl, font, col);
                                if resp.clicked() {
                                    *open_url = Some(href.clone());
                                }
                                resp.on_hover_text(href);
                            } else {
                                paint_small_pill(ui, &lbl, col, bg);
                            }
                        }
                    }
                });
                continue;
            } else {
                for (alt, u, link) in imgs {
                    if is_badge_or_svg_url(&u) {
                        if let Some((lbl, col)) = live_badge_label(&u, &alt, rctx.info) {
                            paint_small_pill(ui, &lbl, col, mk::blend(p.bg_card, col, 0.14));
                        }
                    } else {
                        let mut clicked_url = None;
                        draw_readme_image(ui, &u, &alt, rctx, p, &mut clicked_url);
                        if clicked_url.is_some() {
                            *open_url = link.or(clicked_url);
                        }
                    }
                }
            }
            i += 1;
            continue;
        }

        // Regular paragraph: coalesce consecutive plain lines.
        let mut para = vec![cleaned];
        i += 1;
        while i < lines.len() {
            let nxt = lines[i].trim();
            if nxt.is_empty()
                || nxt.starts_with("```")
                || nxt.starts_with("~~~")
                || nxt.starts_with('#')
                || nxt.starts_with('>')
                || nxt.starts_with('|')
                || nxt.starts_with("<!--")
                || is_hr(nxt)
                || parse_unordered_item(lines[i]).is_some()
                || parse_ordered_item(nxt).is_some()
                || parse_html_heading(nxt).is_some()
            {
                break;
            }
            let c = strip_simple_html(nxt);
            if !extract_images(&c).is_empty() && is_image_only_line(&c) {
                break;
            }
            if !c.trim().is_empty() {
                para.push(c);
            }
            i += 1;
        }
        render_inline_md(ui, &para.join(" "), 11.8, p.text_muted, rctx.info, p, open_url);
        ui.add_space(2.0);
    }
}

/// Extract `(alt, img_url, optional_link_url)` tuples from `[![alt](img)](link)` and `![alt](img)`.
fn extract_images(s: &str) -> Vec<(String, String, Option<String>)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let bytes = s.as_bytes();
    while pos < bytes.len() {
        if bytes[pos] == b'[' && pos + 2 < bytes.len() && bytes[pos + 1] == b'!' && bytes[pos + 2] == b'[' {
            if let Some(alt_end_rel) = s[pos + 3..].find("](") {
                let alt_end = pos + 3 + alt_end_rel;
                if let Some(img_end_rel) = s[alt_end + 2..].find(")](") {
                    let img_end = alt_end + 2 + img_end_rel;
                    if let Some(href_end_rel) = s[img_end + 3..].find(')') {
                        let href_end = img_end + 3 + href_end_rel;
                        out.push((
                            s[pos + 3..alt_end].to_string(),
                            s[alt_end + 2..img_end].to_string(),
                            Some(s[img_end + 3..href_end].to_string()),
                        ));
                        pos = href_end + 1;
                        continue;
                    }
                }
            }
        }
        if bytes[pos] == b'!' && pos + 1 < bytes.len() && bytes[pos + 1] == b'[' {
            if let Some(alt_end_rel) = s[pos + 2..].find("](") {
                let alt_end = pos + 2 + alt_end_rel;
                if let Some(img_end_rel) = s[alt_end + 2..].find(')') {
                    let img_end = alt_end + 2 + img_end_rel;
                    out.push((
                        s[pos + 2..alt_end].to_string(),
                        s[alt_end + 2..img_end].to_string(),
                        None,
                    ));
                    pos = img_end + 1;
                    continue;
                }
            }
        }
        let ch_len = s[pos..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        pos += ch_len;
    }
    out
}

fn is_image_only_line(s: &str) -> bool {
    let mut stripped = s.to_string();
    // Remove all [![...](...)](...) and ![...](...)
    while let Some(start) = stripped.find("[![") {
        if let Some(mid) = stripped[start..].find(")](") {
            if let Some(end) = stripped[start + mid + 3..].find(')') {
                stripped.replace_range(start..start + mid + 3 + end + 1, "");
                continue;
            }
        }
        break;
    }
    while let Some(start) = stripped.find("![") {
        if let Some(mid) = stripped[start..].find("](") {
            if let Some(end) = stripped[start + mid + 2..].find(')') {
                stripped.replace_range(start..start + mid + 2 + end + 1, "");
                continue;
            }
        }
        break;
    }
    stripped
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, '|' | '·' | '•' | '-'))
        .is_empty()
}

fn render_heading(ui: &mut Ui, level: usize, text: &str, p: &tokens::Palette) {
    let size = match level {
        1 => 18.0,
        2 => 15.0,
        3 => 13.5,
        _ => 12.5,
    };
    if level <= 2 {
        ui.add_space(4.0);
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(text)
                .size(size)
                .strong()
                .color(p.text),
        )
        .wrap(),
    );
    if level <= 2 {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter()
            .rect_filled(r, CornerRadius::same(0), p.border.gamma_multiply(0.8));
        ui.add_space(2.0);
    }
}

fn render_md_table(ui: &mut Ui, headers: &[String], rows: &[Vec<String>], p: &tokens::Palette) {
    let max_w = ui.available_width();
    Frame::new()
        .fill(p.bg_primary)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ScrollArea::horizontal()
                .id_salt(("gh-md-tbl-scroll", headers.first().cloned().unwrap_or_default()))
                .max_width((max_w - 16.0).max(120.0))
                .show(ui, |ui| {
                    let cols = headers.len().max(1);
                    egui::Grid::new(ui.make_persistent_id(("gh-md-tbl", headers.first().cloned().unwrap_or_default())))
                        .num_columns(cols)
                        .spacing(vec2(12.0, 4.0))
                        .striped(true)
                        .show(ui, |ui| {
                            for h in headers {
                                ui.label(
                                    egui::RichText::new(strip_simple_html(h))
                                        .size(11.0)
                                        .strong()
                                        .color(p.text),
                                );
                            }
                            ui.end_row();
                            for row in rows {
                                for c in 0..cols {
                                    let cell = row.get(c).map(String::as_str).unwrap_or("");
                                    ui.label(
                                        egui::RichText::new(strip_simple_html(cell))
                                            .size(11.0)
                                            .color(p.text_muted),
                                    );
                                }
                                ui.end_row();
                            }
                        });
                });
        });
}

/// Render inline markdown (`**bold**`, `*italic*`, `` `code` ``, `[text](url)`,
/// `![alt](url)`) using `LayoutJob` for clean wrapping, plus clickable link support.
fn render_inline_md(
    ui: &mut Ui,
    text: &str,
    size: f32,
    base_color: Color32,
    info: Option<&GitHubRepoInfo>,
    p: &tokens::Palette,
    open_url: &mut Option<String>,
) {
    use egui::text::{LayoutJob, TextFormat};

    let mut job = LayoutJob::default();
    let mut first_link: Option<String> = None;

    let normal_fmt = TextFormat {
        font_id: FontId::proportional(size),
        color: base_color,
        ..Default::default()
    };
    let bold_fmt = TextFormat {
        font_id: FontId::new(size, tokens::typography::semibold_family()),
        color: p.text,
        ..Default::default()
    };
    let italic_fmt = TextFormat {
        font_id: FontId::proportional(size),
        italics: true,
        color: base_color,
        ..Default::default()
    };
    let code_fmt = TextFormat {
        font_id: FontId::monospace((size - 0.8).max(10.0)),
        color: p.accent_strong,
        background: p.hover_veil,
        ..Default::default()
    };
    let link_fmt = TextFormat {
        font_id: FontId::proportional(size),
        color: p.accent_strong,
        underline: Stroke::new(1.0, p.accent_strong.gamma_multiply(0.55)),
        ..Default::default()
    };
    let badge_fmt = TextFormat {
        font_id: FontId::new((size - 1.2).max(9.5), tokens::typography::semibold_family()),
        color: p.accent_strong,
        background: mk::blend(p.bg_card, p.accent, 0.14),
        ..Default::default()
    };

    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut buf_start = 0usize;

    let flush = |job: &mut LayoutJob, text: &str, from: usize, to: usize, fmt: &TextFormat| {
        if to > from {
            job.append(&text[from..to], 0.0, fmt.clone());
        }
    };

    while pos < bytes.len() {
        // Image: ![alt](url)
        if bytes[pos] == b'!' && pos + 1 < bytes.len() && bytes[pos + 1] == b'[' {
            if let Some(close_br) = text[pos + 2..].find(']') {
                let alt_end = pos + 2 + close_br;
                if alt_end + 1 < bytes.len() && bytes[alt_end + 1] == b'(' {
                    if let Some(close_par) = text[alt_end + 2..].find(')') {
                        flush(&mut job, text, buf_start, pos, &normal_fmt);
                        let alt = text[pos + 2..alt_end].trim();
                        let img_url = text[alt_end + 2..alt_end + 2 + close_par].trim();
                        if is_badge_or_svg_url(img_url) {
                            if let Some((lbl, _)) = live_badge_label(img_url, alt, info) {
                                job.append(&format!(" {lbl} "), 0.0, badge_fmt.clone());
                                job.append(" ", 0.0, normal_fmt.clone());
                            }
                        } else if !alt.is_empty() {
                            job.append(&format!(" {alt} "), 0.0, badge_fmt.clone());
                            job.append(" ", 0.0, normal_fmt.clone());
                        }
                        pos = alt_end + 2 + close_par + 1;
                        buf_start = pos;
                        continue;
                    }
                }
            }
        }

        // Link: [label](url) (including badge links [![alt](img)](url))
        if bytes[pos] == b'[' {
            if let Some(close_br) = text[pos + 1..].find("](") {
                let label_end = pos + 1 + close_br;
                if let Some(close_par) = text[label_end + 2..].find(')') {
                    flush(&mut job, text, buf_start, pos, &normal_fmt);
                    let raw_label = &text[pos + 1..label_end];
                    let url = text[label_end + 2..label_end + 2 + close_par].trim();
                    let resolved_badge = if let Some(after_bang) = raw_label.strip_prefix("![") {
                        if let Some((alt_part, rest_img)) = after_bang.split_once("](") {
                            let img_u = rest_img.strip_suffix(')').unwrap_or(rest_img);
                            if is_badge_or_svg_url(img_u) {
                                live_badge_label(img_u, alt_part, info).map(|(l, _)| l)
                            } else {
                                Some(alt_part.to_string())
                            }
                        } else {
                            Some(after_bang.split(']').next().unwrap_or("badge").to_string())
                        }
                    } else {
                        Some(raw_label.to_string())
                    };
                    if let Some(clean_label) = resolved_badge.filter(|s| !s.is_empty()) {
                        if first_link.is_none() && (url.starts_with("http://") || url.starts_with("https://")) {
                            first_link = Some(url.to_string());
                        }
                        job.append(&clean_label, 0.0, link_fmt.clone());
                    }
                    pos = label_end + 2 + close_par + 1;
                    buf_start = pos;
                    continue;
                }
            }
        }

        // Inline code: `code`
        if bytes[pos] == b'`' {
            if let Some(end_rel) = text[pos + 1..].find('`') {
                flush(&mut job, text, buf_start, pos, &normal_fmt);
                let inner = &text[pos + 1..pos + 1 + end_rel];
                job.append(&format!(" {inner} "), 0.0, code_fmt.clone());
                pos = pos + 1 + end_rel + 1;
                buf_start = pos;
                continue;
            }
        }

        // Bold: **text** or __text__
        if pos + 1 < bytes.len()
            && ((bytes[pos] == b'*' && bytes[pos + 1] == b'*')
                || (bytes[pos] == b'_' && bytes[pos + 1] == b'_'))
        {
            let delim = &text[pos..pos + 2];
            if let Some(end_rel) = text[pos + 2..].find(delim) {
                flush(&mut job, text, buf_start, pos, &normal_fmt);
                let inner = &text[pos + 2..pos + 2 + end_rel];
                job.append(inner, 0.0, bold_fmt.clone());
                pos = pos + 2 + end_rel + 2;
                buf_start = pos;
                continue;
            }
        }

        // Italic: *text*
        if bytes[pos] == b'*' {
            if let Some(end_rel) = text[pos + 1..].find('*') {
                if end_rel > 0 {
                    flush(&mut job, text, buf_start, pos, &normal_fmt);
                    let inner = &text[pos + 1..pos + 1 + end_rel];
                    job.append(inner, 0.0, italic_fmt.clone());
                    pos = pos + 1 + end_rel + 1;
                    buf_start = pos;
                    continue;
                }
            }
        }

        // Advance one UTF-8 char
        let ch_len = text[pos..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        pos += ch_len;
    }

    flush(&mut job, text, buf_start, text.len(), &normal_fmt);

    if let Some(url) = first_link {
        let r = ui.add(egui::Label::new(job).wrap().sense(Sense::click()));
        if r.clicked() {
            *open_url = Some(url.clone());
        }
        r.on_hover_text(url);
    } else {
        ui.add(egui::Label::new(job).wrap());
    }
}

fn is_hr(s: &str) -> bool {
    if s.len() < 3 {
        return false;
    }
    let ch = s.chars().next().unwrap_or(' ');
    matches!(ch, '-' | '*' | '_') && s.chars().all(|c| c == ch || c == ' ')
}

fn parse_atx_heading(s: &str) -> Option<(usize, &str)> {
    let hashes = s.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && s.as_bytes().get(hashes) == Some(&b' ') {
        Some((hashes, s[hashes + 1..].trim().trim_end_matches('#').trim()))
    } else {
        None
    }
}

fn parse_html_heading(s: &str) -> Option<(usize, String)> {
    let low = s.to_ascii_lowercase();
    for lvl in 1..=4 {
        let open = format!("<h{lvl}");
        let close = format!("</h{lvl}>");
        if let Some(start) = low.find(&open) {
            if let Some(gt) = s[start..].find('>') {
                let inner_start = start + gt + 1;
                if let Some(end) = low[inner_start..].find(&close) {
                    return Some((lvl, s[inner_start..inner_start + end].trim().to_string()));
                }
            }
        }
    }
    None
}

fn is_table_sep(s: &str) -> bool {
    s.starts_with('|')
        && s.contains('-')
        && s.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

fn split_table_row(s: &str) -> Vec<String> {
    s.trim_matches('|')
        .split('|')
        .map(|cell| cell.trim().to_string())
        .collect()
}

fn parse_unordered_item(line: &str) -> Option<(usize, &str)> {
    let spaces = line.bytes().take_while(|&b| b == b' ').count();
    let rest = &line[spaces..];
    for prefix in ["- ", "* ", "+ "] {
        if let Some(item) = rest.strip_prefix(prefix) {
            return Some((spaces / 2, item));
        }
    }
    None
}

fn parse_ordered_item(s: &str) -> Option<(&str, &str)> {
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && s[digits..].starts_with(". ") {
        Some((&s[..digits], &s[digits + 2..]))
    } else {
        None
    }
}

fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    let low = tag.to_ascii_lowercase();
    let dq = format!("{attr}=\"");
    if let Some(pos) = low.find(&dq) {
        let start = pos + dq.len();
        if let Some(end) = tag[start..].find('"') {
            return Some(tag[start..start + end].trim().to_string());
        }
    }
    let sq = format!("{attr}='");
    if let Some(pos) = low.find(&sq) {
        let start = pos + sq.len();
        if let Some(end) = tag[start..].find('\'') {
            return Some(tag[start..start + end].trim().to_string());
        }
    }
    None
}

/// Strip simple HTML tags (`<p>`, `<div>`, `<br>`, `<img src="..." alt="...">`, etc.)
/// while preserving `src` + `alt` on `<img>` tags and converting common HTML entities.
fn strip_simple_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after_lt = &rest[lt + 1..];
        let Some(gt) = after_lt.find('>') else {
            out.push('<');
            out.push_str(after_lt);
            return out;
        };
        let tag = &after_lt[..gt];
        let low = tag.to_ascii_lowercase();
        if low.starts_with("img ") {
            let src = extract_attr(tag, "src").unwrap_or_default();
            let alt = extract_attr(tag, "alt").unwrap_or_default();
            if !src.is_empty() {
                out.push_str(&format!("![{alt}]({src}) "));
            }
        } else if low.starts_with("br") {
            out.push(' ');
        }
        rest = &after_lt[gt + 1..];
    }
    out.push_str(rest);
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}
