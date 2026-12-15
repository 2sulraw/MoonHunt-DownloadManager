//! GitHub repository detection, metadata fetching (repo info, branches,
//! releases, root files, README, contributors), in-card streaming downloads,
//! and local persistence.

use base64::Engine;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

/// Parse a GitHub repository URL into `(owner, repo)`.
///
/// Matches repository root URLs like:
/// - `https://github.com/Lemxy/WinRust`
/// - `https://github.com/Lemxy/WinRust/`
/// - `https://github.com/Lemxy/WinRust.git`
/// - `https://github.com/Lemxy/WinRust/tree/main`
/// - `github.com/Lemxy/WinRust`
///
/// Deliberately returns `None` for direct file/release/archive URLs
/// (`/releases/download/...`, `/archive/...`, `/raw/...`, `/blob/...`, etc.)
/// so those continue to download as regular files.
pub fn parse_github_repo_url(raw: &str) -> Option<(String, String)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let without_scheme = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    let without_www = without_scheme
        .strip_prefix("www.")
        .unwrap_or(without_scheme);
    let rest = without_www.strip_prefix("github.com/")?;
    // Drop query string and fragment.
    let path_only = rest
        .split(['?', '#'])
        .next()
        .unwrap_or(rest)
        .trim_matches('/');
    let parts: Vec<&str> = path_only.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let owner = parts[0];
    let repo_raw = parts[1];
    // Reject non-repo top-level GitHub routes.
    if matches!(
        owner.to_ascii_lowercase().as_str(),
        "features"
            | "enterprise"
            | "pricing"
            | "topics"
            | "collections"
            | "trending"
            | "events"
            | "sponsors"
            | "marketplace"
            | "explore"
            | "settings"
            | "notifications"
            | "login"
            | "signup"
            | "search"
            | "orgs"
            | "about"
            | "security"
    ) {
        return None;
    }
    // Only accept `/owner/repo` or `/owner/repo/tree/<branch>` (not direct
    // download links like `/releases/download/...`, `/archive/...`, `/blob/...`).
    if parts.len() > 2 && parts[2] != "tree" {
        return None;
    }
    let repo = repo_raw.strip_suffix(".git").unwrap_or(repo_raw);
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    let valid_seg = |seg: &str| {
        seg.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !valid_seg(owner) || !valid_seg(repo) {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
    #[serde(default)]
    pub download_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    pub name: String,
    pub published_at: String,
    pub prerelease: bool,
    pub zipball_url: String,
    #[serde(default)]
    pub tarball_url: String,
    pub assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubContributor {
    pub login: String,
    pub avatar_url: String,
    pub contributions: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRepoFile {
    pub name: String,
    pub path: String,
    /// `"dir"` or `"file"`
    pub kind: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRepoInfo {
    pub owner: String,
    pub repo: String,
    pub full_name: String,
    pub html_url: String,
    pub description: String,
    pub avatar_url: String,
    pub stars: u64,
    pub forks: u64,
    pub watchers: u64,
    pub default_branch: String,
    pub language: Option<String>,
    pub homepage: Option<String>,
    pub topics: Vec<String>,
    pub license_name: Option<String>,
    pub license_spdx: Option<String>,
    pub branches: Vec<String>,
    pub releases: Vec<GitHubRelease>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubCommitInfo {
    pub sha: String,
    pub message: String,
    pub author: String,
    pub date: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GitHubRepoDetails {
    pub files: Vec<GitHubRepoFile>,
    pub readme: Option<String>,
    pub contributors: Vec<GitHubContributor>,
    #[serde(default)]
    pub last_commit: Option<GitHubCommitInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedGitHubHistoryItem {
    /// `"source"` or `"release"`
    pub kind: String,
    pub label: String,
    pub filename: String,
    pub path: String,
    pub size: u64,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedGitHubRepo {
    pub id: String,
    pub owner: String,
    pub repo: String,
    pub url: String,
    pub save_dir: String,
    pub selected_branch: String,
    pub selected_release_idx: usize,
    pub selected_asset_idx: usize,
    #[serde(default)]
    pub added_at: u64,
    pub info: Option<GitHubRepoInfo>,
    pub history: Vec<SavedGitHubHistoryItem>,
}

fn shared_client(
    cache: &std::sync::OnceLock<std::sync::Mutex<Option<(Option<String>, reqwest::Client)>>>,
    proxy_url: Option<&str>,
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
) -> Result<reqwest::Client, String> {
    let key = proxy_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let lock = cache.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_key, client)) = guard.as_ref() {
        if cached_key == &key {
            return Ok(client.clone());
        }
    }
    let mut b = reqwest::Client::builder().user_agent("MoonHunt-DownloadManager");
    if let Some(t) = timeout {
        b = b.timeout(t);
    }
    if let Some(ct) = connect_timeout {
        b = b.connect_timeout(ct);
    }
    if let Some(ref p) = key {
        if let Ok(proxy) = reqwest::Proxy::all(p) {
            b = b.proxy(proxy);
        }
    }
    let client = b.build().map_err(|e| format!("HTTP client error: {e}"))?;
    *guard = Some((key, client.clone()));
    Ok(client)
}

fn build_client(proxy_url: Option<&str>) -> Result<reqwest::Client, String> {
    static API_CLIENT: std::sync::OnceLock<
        std::sync::Mutex<Option<(Option<String>, reqwest::Client)>>,
    > = std::sync::OnceLock::new();
    shared_client(&API_CLIENT, proxy_url, Some(Duration::from_secs(30)), None)
}

fn build_download_client(proxy_url: Option<&str>) -> Result<reqwest::Client, String> {
    static DL_CLIENT: std::sync::OnceLock<
        std::sync::Mutex<Option<(Option<String>, reqwest::Client)>>,
    > = std::sync::OnceLock::new();
    shared_client(&DL_CLIENT, proxy_url, None, Some(Duration::from_secs(20)))
}

pub async fn fetch_repo_info(
    owner: &str,
    repo: &str,
    proxy_url: Option<&str>,
) -> Result<GitHubRepoInfo, String> {
    let client = build_client(proxy_url)?;
    let base = format!("https://api.github.com/repos/{owner}/{repo}");
    let branches_url = format!("{base}/branches?per_page=100");
    let releases_url = format!("{base}/releases?per_page=30");

    let (repo_res, branches_res, releases_res) = tokio::join!(
        client
            .get(&base)
            .header("Accept", "application/vnd.github+json")
            .send(),
        client
            .get(&branches_url)
            .header("Accept", "application/vnd.github+json")
            .send(),
        client
            .get(&releases_url)
            .header("Accept", "application/vnd.github+json")
            .send(),
    );

    let repo_resp = repo_res.map_err(|e| format!("GitHub request failed: {e}"))?;
    if !repo_resp.status().is_success() {
        let code = repo_resp.status();
        let body = repo_resp.text().await.unwrap_or_default();
        let msg = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_owned))
            .unwrap_or_else(|| format!("HTTP {code}"));
        return Err(format!("GitHub API error: {msg}"));
    }
    let repo_json: serde_json::Value = repo_resp
        .json()
        .await
        .map_err(|e| format!("Invalid GitHub JSON: {e}"))?;

    let default_branch = repo_json
        .get("default_branch")
        .and_then(|v| v.as_str())
        .unwrap_or("main")
        .to_string();

    let mut branches: Vec<String> = Vec::new();
    if let Ok(resp) = branches_res {
        if resp.status().is_success() {
            if let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await {
                for b in arr {
                    if let Some(name) = b.get("name").and_then(|v| v.as_str()) {
                        branches.push(name.to_string());
                    }
                }
            }
        }
    }
    if branches.is_empty() {
        branches.push(default_branch.clone());
    } else if let Some(pos) = branches.iter().position(|b| b == &default_branch) {
        if pos > 0 {
            let def = branches.remove(pos);
            branches.insert(0, def);
        }
    }

    let mut releases: Vec<GitHubRelease> = Vec::new();
    if let Ok(resp) = releases_res {
        if resp.status().is_success() {
            if let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await {
                for r in arr {
                    let tag_name = r
                        .get("tag_name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if tag_name.is_empty() {
                        continue;
                    }
                    let name = r
                        .get("name")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&tag_name)
                        .to_string();
                    let published_at = r
                        .get("published_at")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let prerelease = r
                        .get("prerelease")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let zipball_url = r
                        .get("zipball_url")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            format!("https://github.com/{owner}/{repo}/archive/refs/tags/{tag_name}.zip")
                        });
                    let tarball_url = r
                        .get("tarball_url")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            format!("https://github.com/{owner}/{repo}/archive/refs/tags/{tag_name}.tar.gz")
                        });
                    let mut assets = Vec::new();
                    if let Some(a_arr) = r.get("assets").and_then(|v| v.as_array()) {
                        for a in a_arr {
                            let aname = a
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let dl = a
                                .get("browser_download_url")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let sz = a.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                            let dc = a.get("download_count").and_then(|v| v.as_u64()).unwrap_or(0);
                            if !aname.is_empty() && !dl.is_empty() {
                                assets.push(GitHubReleaseAsset {
                                    name: aname,
                                    download_url: dl,
                                    size: sz,
                                    download_count: dc,
                                });
                            }
                        }
                    }
                    releases.push(GitHubRelease {
                        tag_name,
                        name,
                        published_at,
                        prerelease,
                        zipball_url,
                        tarball_url,
                        assets,
                    });
                }
            }
        }
    }

    let full_name = repo_json
        .get("full_name")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{owner}/{repo}"));
    let html_url = repo_json
        .get("html_url")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("https://github.com/{owner}/{repo}"));
    let description = repo_json
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let avatar_url = repo_json
        .get("owner")
        .and_then(|o| o.get("avatar_url"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let stars = repo_json
        .get("stargazers_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let forks = repo_json
        .get("forks_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let watchers = repo_json
        .get("subscribers_count")
        .and_then(|v| v.as_u64())
        .or_else(|| repo_json.get("watchers_count").and_then(|v| v.as_u64()))
        .unwrap_or(0);
    let language = repo_json
        .get("language")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let homepage = repo_json
        .get("homepage")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let topics = repo_json
        .get("topics")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let license_obj = repo_json.get("license").filter(|v| !v.is_null());
    let license_name = license_obj
        .and_then(|l| l.get("name"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let license_spdx = license_obj
        .and_then(|l| l.get("spdx_id"))
        .and_then(|v| v.as_str())
        .filter(|s| *s != "NOASSERTION")
        .map(str::to_owned);

    Ok(GitHubRepoInfo {
        owner: owner.to_string(),
        repo: repo.to_string(),
        full_name,
        html_url,
        description,
        avatar_url,
        stars,
        forks,
        watchers,
        default_branch,
        language,
        homepage,
        topics,
        license_name,
        license_spdx,
        branches,
        releases,
    })
}

pub async fn fetch_repo_details(
    owner: &str,
    repo: &str,
    branch: &str,
    proxy_url: Option<&str>,
) -> Result<GitHubRepoDetails, String> {
    let client = build_client(proxy_url)?;
    let ref_q = urlencoding::encode(branch);
    let contents_url = format!("https://api.github.com/repos/{owner}/{repo}/contents?ref={ref_q}");
    let readme_url = format!("https://api.github.com/repos/{owner}/{repo}/readme?ref={ref_q}");
    let contrib_url = format!("https://api.github.com/repos/{owner}/{repo}/contributors?per_page=100&anon=1");
    let commits_url = format!("https://api.github.com/repos/{owner}/{repo}/commits?sha={ref_q}&per_page=30");

    let (contents_res, readme_res, contrib_res, commits_res) = tokio::join!(
        client
            .get(&contents_url)
            .header("Accept", "application/vnd.github+json")
            .send(),
        client
            .get(&readme_url)
            .header("Accept", "application/vnd.github+json")
            .send(),
        client
            .get(&contrib_url)
            .header("Accept", "application/vnd.github+json")
            .send(),
        client
            .get(&commits_url)
            .header("Accept", "application/vnd.github+json")
            .send(),
    );

    let mut files = Vec::new();
    if let Ok(resp) = contents_res {
        if resp.status().is_success() {
            if let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await {
                for f in arr {
                    let name = f.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let path = f.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let kind = f.get("type").and_then(|v| v.as_str()).unwrap_or("file").to_string();
                    let size = f.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                    if !name.is_empty() {
                        files.push(GitHubRepoFile { name, path, kind, size });
                    }
                }
            }
        }
    }
    // Directories first, then alphabetical.
    files.sort_by(|a, b| {
        let ad = a.kind == "dir";
        let bd = b.kind == "dir";
        bd.cmp(&ad)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    let mut readme = None;
    if let Ok(resp) = readme_res {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<serde_json::Value>().await {
                if let Some(content) = v.get("content").and_then(|c| c.as_str()) {
                    let cleaned: String = content.chars().filter(|c| !c.is_whitespace()).collect();
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&cleaned) {
                        if let Ok(text) = String::from_utf8(bytes) {
                            readme = Some(text);
                        }
                    }
                }
            }
        }
    }

    let mut contributors = Vec::new();
    if let Ok(resp) = contrib_res {
        if resp.status().is_success() {
            if let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await {
                for c in arr {
                    let login = c
                        .get("login")
                        .or_else(|| c.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let avatar_url = c
                        .get("avatar_url")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let contributions = c.get("contributions").and_then(|v| v.as_u64()).unwrap_or(0);
                    if !login.is_empty() {
                        contributors.push(GitHubContributor {
                            login,
                            avatar_url,
                            contributions,
                        });
                    }
                }
            }
        }
    }

    let mut last_commit = None;
    let mut commit_authors: std::collections::HashMap<String, (String, u64)> =
        std::collections::HashMap::new();
    if let Ok(resp) = commits_res {
        if resp.status().is_success() {
            if let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await {
                if let Some(c) = arr.first() {
                    let sha = c
                        .get("sha")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .chars()
                        .take(7)
                        .collect::<String>();
                    let msg_full = c
                        .get("commit")
                        .and_then(|cm| cm.get("message"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let message = msg_full.lines().next().unwrap_or("").trim().to_string();
                    let author = c
                        .get("author")
                        .and_then(|a| a.get("login"))
                        .and_then(|v| v.as_str())
                        .or_else(|| {
                            c.get("commit")
                                .and_then(|cm| cm.get("author"))
                                .and_then(|a| a.get("name"))
                                .and_then(|v| v.as_str())
                        })
                        .unwrap_or("")
                        .to_string();
                    let date = c
                        .get("commit")
                        .and_then(|cm| cm.get("author"))
                        .and_then(|a| a.get("date"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if !sha.is_empty() || !message.is_empty() {
                        last_commit = Some(GitHubCommitInfo {
                            sha,
                            message,
                            author,
                            date,
                        });
                    }
                }
                for c in &arr {
                    let login = c
                        .get("author")
                        .and_then(|a| a.get("login"))
                        .and_then(|v| v.as_str())
                        .or_else(|| {
                            c.get("commit")
                                .and_then(|cm| cm.get("author"))
                                .and_then(|a| a.get("name"))
                                .and_then(|v| v.as_str())
                        })
                        .unwrap_or("")
                        .to_string();
                    let avatar_url = c
                        .get("author")
                        .and_then(|a| a.get("avatar_url"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if !login.is_empty() {
                        let entry = commit_authors
                            .entry(login)
                            .or_insert_with(|| (avatar_url.clone(), 0));
                        if entry.0.is_empty() && !avatar_url.is_empty() {
                            entry.0 = avatar_url;
                        }
                        entry.1 += 1;
                    }
                }
            }
        }
    }

    if contributors.is_empty() && !commit_authors.is_empty() {
        for (login, (avatar_url, contributions)) in commit_authors {
            contributors.push(GitHubContributor {
                login,
                avatar_url,
                contributions,
            });
        }
        contributors.sort_by(|a, b| b.contributions.cmp(&a.contributions));
    }

    Ok(GitHubRepoDetails {
        files,
        readme,
        contributors,
        last_commit,
    })
}

pub async fn fetch_avatar_bytes(url: &str, proxy_url: Option<&str>) -> Result<Vec<u8>, String> {
    let client = build_client(proxy_url)?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Avatar fetch failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Avatar HTTP {}", resp.status()));
    }
    resp.bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| format!("Avatar read failed: {e}"))
}

/// Stream a GitHub source ZIP or release asset directly to disk without creating
/// a separate aria2 download card. Emits `gh-dl-progress` and `gh-dl-done`.
#[derive(Default)]
struct DlControl {
    paused: std::sync::atomic::AtomicBool,
    cancelled: std::sync::atomic::AtomicBool,
}

fn dl_controls(
) -> &'static std::sync::Mutex<std::collections::HashMap<(String, String), std::sync::Arc<DlControl>>>
{
    static MAP: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(String, String), std::sync::Arc<DlControl>>>,
    > = std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

struct DlControlGuard {
    key: (String, String),
}

impl Drop for DlControlGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = dl_controls().lock() {
            map.remove(&self.key);
        }
    }
}

pub fn set_download_paused(repo_id: &str, slot: &str, paused: bool) {
    if let Ok(map) = dl_controls().lock() {
        if let Some(ctrl) = map.get(&(repo_id.to_owned(), slot.to_owned())) {
            ctrl.paused
                .store(paused, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

pub fn cancel_download(repo_id: &str, slot: &str) {
    if let Ok(map) = dl_controls().lock() {
        if let Some(ctrl) = map.get(&(repo_id.to_owned(), slot.to_owned())) {
            ctrl.cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

struct RepoThrottle {
    tokens: f64,
    last: Instant,
}

async fn throttle_repo_download(app: &crate::ctx::AppHandle, chunk_bytes: usize) {
    let limit_kbps = app
        .state()
        .proxy_settings
        .lock()
        .ok()
        .map(|s| s.global_max_download_speed())
        .unwrap_or(0);
    if limit_kbps == 0 || chunk_bytes == 0 {
        return;
    }
    let limit_bps = (limit_kbps as f64) * 1024.0;
    static THROTTLE: std::sync::OnceLock<std::sync::Mutex<RepoThrottle>> =
        std::sync::OnceLock::new();
    let lock = THROTTLE.get_or_init(|| {
        std::sync::Mutex::new(RepoThrottle {
            tokens: 0.0,
            last: Instant::now(),
        })
    });
    let wait_secs = {
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let elapsed = (now - st.last).as_secs_f64().clamp(0.0, 1.0);
        st.last = now;
        st.tokens = (st.tokens + elapsed * limit_bps).min(limit_bps * 0.5);
        st.tokens -= chunk_bytes as f64;
        if st.tokens < 0.0 {
            (-st.tokens) / limit_bps
        } else {
            0.0
        }
    };
    if wait_secs > 0.005 {
        tokio::time::sleep(Duration::from_secs_f64(wait_secs.min(1.0))).await;
    }
}

pub async fn download_file_with_progress(
    app: crate::ctx::AppHandle,
    repo_id: String,
    slot: String,
    label: String,
    url: String,
    save_dir: String,
    filename: String,
    proxy_url: Option<String>,
) -> Result<String, String> {
    let emit_early_err = |err: String| -> Result<String, String> {
        app.emit(
            "gh-dl-done",
            serde_json::json!({
                "id": repo_id,
                "slot": slot,
                "ok": false,
                "label": label,
                "filename": filename,
                "error": err,
            }),
        );
        Err(err)
    };
    let client = match build_download_client(proxy_url.as_deref()) {
        Ok(c) => c,
        Err(e) => return emit_early_err(e),
    };
    let dir = if save_dir.trim().is_empty() {
        crate::state::get_default_download_dir()
    } else {
        save_dir
    };
    let dir_path = Path::new(&dir);
    if let Err(e) = std::fs::create_dir_all(dir_path) {
        return emit_early_err(format!("Failed to create folder: {e}"));
    }

    // Avoid overwriting an existing file with the same name.
    let mut dest = dir_path.join(&filename);
    if dest.exists() {
        let stem = Path::new(&filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&filename);
        let ext = Path::new(&filename)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        for n in 1..1000 {
            let cand = if ext.is_empty() {
                format!("{stem} ({n})")
            } else {
                format!("{stem} ({n}).{ext}")
            };
            let p = dir_path.join(&cand);
            if !p.exists() {
                dest = p;
                break;
            }
        }
    }
    let final_filename = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&filename)
        .to_string();

    let resp = match client.get(&url).send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            let err = format!("HTTP {}", r.status());
            app.emit(
                "gh-dl-done",
                serde_json::json!({
                    "id": repo_id,
                    "slot": slot,
                    "ok": false,
                    "label": label,
                    "filename": final_filename,
                    "error": err,
                }),
            );
            return Err(err);
        }
        Err(e) => {
            let err = format!("Download failed: {e}");
            app.emit(
                "gh-dl-done",
                serde_json::json!({
                    "id": repo_id,
                    "slot": slot,
                    "ok": false,
                    "label": label,
                    "filename": final_filename,
                    "error": err,
                }),
            );
            return Err(err);
        }
    };

    let total = resp.content_length().unwrap_or(0);
    let ctrl = std::sync::Arc::new(DlControl::default());
    let key = (repo_id.clone(), slot.clone());
    if let Ok(mut map) = dl_controls().lock() {
        map.insert(key.clone(), ctrl.clone());
    }
    let _guard = DlControlGuard { key };

    let mut file = tokio::fs::File::create(&dest)
        .await
        .map_err(|e| format!("Failed to create file: {e}"))?;
    let mut stream = resp.bytes_stream();
    let mut downloaded: u64 = 0;
    let mut window_bytes: u64 = 0;
    let mut last_emit = Instant::now() - Duration::from_millis(200);

    loop {
        if ctrl.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            drop(file);
            let _ = tokio::fs::remove_file(&dest).await;
            app.emit(
                "gh-dl-done",
                serde_json::json!({
                    "id": repo_id,
                    "slot": slot,
                    "ok": false,
                    "cancelled": true,
                    "label": label,
                    "filename": final_filename,
                }),
            );
            return Ok(String::new());
        }
        if ctrl.paused.load(std::sync::atomic::Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(100)).await;
            last_emit = Instant::now();
            window_bytes = 0;
            continue;
        }
        let Some(chunk) = stream.next().await else {
            break;
        };
        match chunk {
            Ok(bytes) => {
                if ctrl.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                    drop(file);
                    let _ = tokio::fs::remove_file(&dest).await;
                    app.emit(
                        "gh-dl-done",
                        serde_json::json!({
                            "id": repo_id,
                            "slot": slot,
                            "ok": false,
                            "cancelled": true,
                            "label": label,
                            "filename": final_filename,
                        }),
                    );
                    return Ok(String::new());
                }
                if let Err(e) = file.write_all(&bytes).await {
                    let err = format!("Write error: {e}");
                    drop(file);
                    let _ = tokio::fs::remove_file(&dest).await;
                    app.emit(
                        "gh-dl-done",
                        serde_json::json!({
                            "id": repo_id,
                            "slot": slot,
                            "ok": false,
                            "label": label,
                            "filename": final_filename,
                            "error": err,
                        }),
                    );
                    return Err(err);
                }
                let n = bytes.len();
                downloaded += n as u64;
                window_bytes += n as u64;
                throttle_repo_download(&app, n).await;
                let elapsed = last_emit.elapsed();
                if elapsed >= Duration::from_millis(120) {
                    let secs = elapsed.as_secs_f64().max(0.05);
                    let speed = (window_bytes as f64 / secs) as u64;
                    window_bytes = 0;
                    let progress = if total > 0 {
                        (downloaded as f32 / total as f32 * 100.0).clamp(0.0, 100.0)
                    } else {
                        -1.0
                    };
                    app.emit(
                        "gh-dl-progress",
                        serde_json::json!({
                            "id": repo_id,
                            "slot": slot,
                            "downloaded": downloaded,
                            "total": total,
                            "progress": progress,
                            "speed": speed,
                        }),
                    );
                    last_emit = Instant::now();
                }
            }
            Err(e) => {
                let err = format!("Stream error: {e}");
                drop(file);
                let _ = tokio::fs::remove_file(&dest).await;
                app.emit(
                    "gh-dl-done",
                    serde_json::json!({
                        "id": repo_id,
                        "slot": slot,
                        "ok": false,
                        "label": label,
                        "filename": final_filename,
                        "error": err,
                    }),
                );
                return Err(err);
            }
        }
    }

    let _ = file.flush().await;
    let dest_str = dest.to_string_lossy().to_string();
    app.emit(
        "gh-dl-done",
        serde_json::json!({
            "id": repo_id,
            "slot": slot,
            "ok": true,
            "label": label,
            "filename": final_filename,
            "path": dest_str,
            "size": downloaded,
        }),
    );
    Ok(format!("Downloaded {final_filename}"))
}

fn storage_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("com.werlos.moonhunt-rust")
        .join("github_repos.json")
}

pub fn load_saved_repos() -> Vec<SavedGitHubRepo> {
    let p = storage_path();
    let Ok(text) = std::fs::read_to_string(p) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn save_repos(repos: &[SavedGitHubRepo]) {
    let p = storage_path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(repos) {
        let _ = std::fs::write(p, json);
    }
}

#[cfg(test)]
mod tests {
    use super::parse_github_repo_url;

    #[test]
    fn parses_standard_repo_urls() {
        assert_eq!(
            parse_github_repo_url("https://github.com/Lemxy/WinRust"),
            Some(("Lemxy".into(), "WinRust".into()))
        );
        assert_eq!(
            parse_github_repo_url("https://github.com/Lemxy/WinRust/"),
            Some(("Lemxy".into(), "WinRust".into()))
        );
        assert_eq!(
            parse_github_repo_url("https://github.com/Lemxy/WinRust.git"),
            Some(("Lemxy".into(), "WinRust".into()))
        );
        assert_eq!(
            parse_github_repo_url("github.com/Lemxy/WinRust/tree/main"),
            Some(("Lemxy".into(), "WinRust".into()))
        );
    }

    #[test]
    fn rejects_direct_downloads_and_non_repos() {
        assert_eq!(
            parse_github_repo_url("https://github.com/Lemxy/WinRust/releases/download/v1.0/app.zip"),
            None
        );
        assert_eq!(
            parse_github_repo_url("https://github.com/Lemxy/WinRust/archive/refs/heads/main.zip"),
            None
        );
        assert_eq!(parse_github_repo_url("https://github.com/explore"), None);
        assert_eq!(parse_github_repo_url("https://example.com/a/b"), None);
    }
}
