//! aria2 integration: JSON-RPC client, process lifecycle, and Tauri commands.

mod client;
mod process;

pub use client::Aria2Client;
pub use process::{kill_aria2c, spawn_aria2};

use crate::state::{
    db, lock, set_current_rpc_port, DownloadRecord, DownloadSchedule, PendingDownload,
    PerDownloadProxy, ProxySettings,
};
use crate::util::{decode_thunder_url, extract_filename_from_url, sanitize_filename};
use urlencoding::decode as url_decode;
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicBool, Ordering};

static ARIA2_SPAWN_GUARD: AtomicBool = AtomicBool::new(false);
static ARIA2_LAST_SPAWN: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
static ARIA2_HAS_SPAWNED: AtomicBool = AtomicBool::new(false);

/// Apply proxy credentials to a running aria2 instance via RPC.
async fn apply_proxy_creds(settings: &ProxySettings, client: &Aria2Client) {
    if settings.proxy_type != "none" && !settings.proxy_host.is_empty() {
        let mut cred_options = Map::new();
        if !settings.proxy_user.is_empty() {
            cred_options.insert("all-proxy-user".to_string(), json!(settings.proxy_user));
        }
        if !settings.proxy_pass.is_empty() {
            cred_options.insert("all-proxy-passwd".to_string(), json!(settings.proxy_pass));
        }
        if !cred_options.is_empty() {
            if let Err(e) = client.change_global_option(cred_options).await {
                println!("[!] Failed to apply proxy credentials: {}", e);
            } else {
                println!("[âœ“] Proxy credentials applied");
            }
        }
    }
}

use std::collections::HashMap;

/// Store headers from extension downloads so reqwest retry can use them.
static DOWNLOAD_HEADERS: std::sync::Mutex<Option<HashMap<String, HashMap<String, String>>>> =
    std::sync::Mutex::new(None);

fn get_download_headers() -> std::sync::MutexGuard<'static, Option<HashMap<String, HashMap<String, String>>>> {
    DOWNLOAD_HEADERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Look up stored headers for a URL (used by reqwest retry fallback).
pub fn lookup_download_headers(url: &str) -> Option<HashMap<String, String>> {
    let map = DOWNLOAD_HEADERS.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref()?.get(url).cloned()
}

fn global_speed_limit_value(settings: &ProxySettings) -> String {
    let effective_speed_kb = settings.global_max_download_speed();
    if effective_speed_kb > 0 {
        (effective_speed_kb as u64 * 1024).to_string()
    } else {
        "0".to_string()
    }
}

// â”€â”€ Process commands â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

pub async fn start_aria2_with_settings(
    settings: ProxySettings,
    app: crate::ctx::AppHandle,
) -> Result<String, String> {
    {
        let state = app.state();
        let mut guard = lock(&state.proxy_settings)?;
        *guard = settings.clone();
    }

    // One-shot per lifecycle â€” but verify the daemon is actually alive so a
    // crash doesn't leave the app unable to revive it.
    if ARIA2_HAS_SPAWNED.load(Ordering::SeqCst) {
        if let Ok(client) = Aria2Client::new() {
            if client.get_version().await.is_ok() {
                println!("[aria2] Already spawned â€” skipping");
                return Ok("already spawned".into());
            }
        }
        println!("[aria2] Spawned before but not responding â€” respawning");
        reset_spawn_state();
    }

    spawn_and_wait(&settings, &app).await
}

/// Clear the one-shot spawn bookkeeping so a fresh start is allowed
/// (used after an explicit shutdown / before a (re)start).
fn reset_spawn_state() {
    ARIA2_HAS_SPAWNED.store(false, Ordering::SeqCst);
    ARIA2_SPAWN_GUARD.store(false, Ordering::SeqCst);
    *ARIA2_LAST_SPAWN.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Spawn aria2c and wait until its RPC endpoint answers, then push proxy
/// credentials. Shared by boot, Start and Restart.
async fn spawn_and_wait(settings: &ProxySettings, app: &crate::ctx::AppHandle) -> Result<String, String> {
    if ARIA2_SPAWN_GUARD.swap(true, Ordering::SeqCst) {
        println!("[aria2] Spawn already in progress â€” skipping");
        ARIA2_SPAWN_GUARD.store(false, Ordering::SeqCst);
        return Ok("spawn in progress".into());
    }

    *ARIA2_LAST_SPAWN.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    spawn_aria2(settings, app, true)?;
    ARIA2_HAS_SPAWNED.store(true, Ordering::SeqCst);

    // Wait for aria2 to be ready, then apply proxy credentials via RPC
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let client = loop {
        if std::time::Instant::now() >= deadline {
            ARIA2_SPAWN_GUARD.store(false, Ordering::SeqCst);
            return Ok("aria2 started (proxy credentials may not be applied â€” timed out waiting)".into());
        }
        match Aria2Client::new() {
            Ok(c) => {
                if c.call_string("aria2.getVersion", vec![]).await.is_ok() {
                    break c;
                }
            }
            Err(_) => {}
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };

    // Apply proxy credentials via RPC
    apply_proxy_creds(settings, &client).await;

    ARIA2_SPAWN_GUARD.store(false, Ordering::SeqCst);
    Ok("success".to_string())
}

/// Start the aria2c daemon from the settings stored in the DB.
/// No-op when it is already responding.
pub async fn start_aria2(app: crate::ctx::AppHandle) -> Result<String, String> {
    if let Ok(client) = Aria2Client::new() {
        if client.get_version().await.is_ok() {
            return Ok("aria2 is already running".into());
        }
    }
    let settings = crate::db::load_settings_from_db()?;
    kill_aria2c();
    reset_spawn_state();
    spawn_and_wait(&settings, &app).await?;
    Ok("aria2 started".to_string())
}

/// Restart the aria2c daemon from the settings stored in the DB.
pub async fn restart_aria2(app: crate::ctx::AppHandle) -> Result<String, String> {
    let settings = crate::db::load_settings_from_db()?;
    kill_aria2c();
    reset_spawn_state();
    // Let the old process release the RPC port before rebinding.
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    spawn_and_wait(&settings, &app).await?;
    Ok("aria2 restarted".to_string())
}

/// Gracefully stop the aria2c daemon (RPC shutdown, kill fallback) and clear
/// the spawn bookkeeping so `start_aria2` can launch it again.
pub async fn shutdown_aria2() -> Result<String, String> {
    let graceful = match Aria2Client::new() {
        Ok(client) => client.shutdown().await.is_ok(),
        Err(_) => false,
    };
    // Reap leftovers either way (graceful shutdown is async server-side).
    if graceful {
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    }
    kill_aria2c();
    reset_spawn_state();
    if graceful {
        Ok("aria2 shut down gracefully".to_string())
    } else {
        Ok("aria2 process stopped".to_string())
    }
}

/// Read the `--version` string directly from the bundled `aria2-moonhunt` binary.
pub fn get_aria2_cli_version() -> Option<String> {
    let bin = process::resolve_aria2c_bin().ok()?;
    let out = crate::util::cmd_no_window(&bin.to_string_lossy())
        .arg("--version")
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().last())
        .map(|s| s.trim().trim_start_matches('v').to_string())
        .filter(|s| !s.is_empty())
}

/// Compare the bundled aria2-moonhunt version against the latest GitHub release.
/// Check-only: engine updates ship with MoonHunt app releases.
pub async fn check_aria2_update() -> Result<Value, String> {
    // Prefer `--version` from aria2-moonhunt (e.g. "1.0.1"), fall back to RPC.
    let mut current = get_aria2_cli_version().unwrap_or_default();
    if current.is_empty() {
        if let Ok(client) = Aria2Client::new() {
            if let Ok(v) = client.get_version().await {
                current = v
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim_start_matches('v')
                    .to_string();
            }
        }
    }
    if current.is_empty() {
        return Err("Could not determine local aria2-moonhunt version".to_string());
    }

    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .user_agent("MoonHunt")
        .build()
        .map_err(|e| format!("Failed to build client: {}", e))?;
    let body: Value = http
        .get("https://api.github.com/repos/2sulraw/aria2-moonhunt/releases/latest")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Update check failed: {}", e))?
        .json()
        .await
        .map_err(|e| format!("Update check failed: {}", e))?;
    let tag = body
        .get("tag_name")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string();
    let url = body
        .get("html_url")
        .and_then(|u| u.as_str())
        .unwrap_or("https://github.com/2sulraw/aria2-moonhunt/releases")
        .to_string();
    let normalized = tag.trim_start_matches('v').trim_start_matches("release-");
    let update_available = match (
        semver::Version::parse(&current),
        semver::Version::parse(normalized),
    ) {
        (Ok(local), Ok(remote)) => remote > local,
        _ => false,
    };
    Ok(json!({
        "current": current,
        "latest": tag,
        "latestVersion": tag,
        "updateAvailable": update_available,
        "url": url,
    }))
}

// â”€â”€ Settings â†’ aria2 â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

pub async fn set_proxy(settings: ProxySettings, app: crate::ctx::AppHandle) -> Result<String, String> {
    {
        let state = app.state();
        let mut guard = lock(&state.proxy_settings)?;
        *guard = settings.clone();
    }

    // aria2-moonhunt natively supports both http:// and socks5:// in --all-proxy.
    let proxy_url = if (settings.proxy_type == "http" || settings.proxy_type == "socks5")
        && !settings.proxy_host.is_empty()
    {
        format!(
            "{}://{}:{}",
            settings.proxy_type, settings.proxy_host, settings.proxy_port
        )
    } else {
        String::new()
    };

    let mut proxy_options = Map::new();
    proxy_options.insert("all-proxy".to_string(), json!(proxy_url));
    if !proxy_url.is_empty() {
        proxy_options.insert("all-proxy-user".to_string(), json!(settings.proxy_user));
        proxy_options.insert("all-proxy-passwd".to_string(), json!(settings.proxy_pass));
    } else {
        proxy_options.insert("all-proxy-user".to_string(), json!(""));
        proxy_options.insert("all-proxy-passwd".to_string(), json!(""));
    }

    let speed_limit = global_speed_limit_value(&settings);
    if speed_limit == "0" {
        println!("[*] Speed limit disabled (unlimited)");
    } else {
        println!("[*] Speed limit set to: {} bytes/s", speed_limit);
    }

    let client = Aria2Client::new()?;

    // Apply the speed limit first so new downloads pick it up immediately.
    let mut speed_options = Map::new();
    speed_options.insert("max-overall-download-limit".to_string(), json!(speed_limit.clone()));
    speed_options.insert("max-download-limit".to_string(), json!(speed_limit.clone()));
    if let Err(e) = client.change_global_option(speed_options).await {
        return Err(format!("Failed to apply global speed limit to aria2: {}", e));
    }

    // Proxy stays best-effort: aria2 may reject proxy types it does not
    // support, but the speed limit above must still take effect.
    if let Err(e) = client.change_global_option(proxy_options).await {
        println!("[!] changeGlobalOption (proxy) failed: {}", e);
    }

    // Apply the limit to active and queued (including paused) downloads.
    let mut dl_options = Map::new();
    dl_options.insert("max-download-limit".to_string(), json!(speed_limit));
    let (applied, failed) = client.change_option_on_all(dl_options).await?;
    if failed > 0 {
        println!(
            "[!] Global speed limit: applied to {} downloads, {} failed",
            applied, failed
        );
    }

    Ok(format!(
        "Settings saved and applied to {} active/waiting downloads",
        applied
    ))
}

pub async fn apply_global_speed_limit(settings: ProxySettings) -> Result<String, String> {
    let speed_limit = global_speed_limit_value(&settings);
    if speed_limit == "0" {
        println!("[*] Applying unlimited download speed");
    } else {
        println!("[*] Applying download speed limit: {} bytes/s", speed_limit);
    }

    let client = Aria2Client::new()?;

    let mut global_options = Map::new();
    global_options.insert("max-overall-download-limit".to_string(), json!(speed_limit.clone()));
    global_options.insert("max-download-limit".to_string(), json!(speed_limit.clone()));
    client
        .change_global_option(global_options)
        .await
        .map_err(|e| format!("Failed to apply global speed limit to aria2: {}", e))?;

    let mut dl_options = Map::new();
    dl_options.insert("max-download-limit".to_string(), json!(speed_limit));
    let (applied, failed) = client.change_option_on_all(dl_options).await?;
    if failed > 0 {
        println!(
            "[!] Global speed limit: applied to {} downloads, {} failed",
            applied, failed
        );
    }

    Ok(format!(
        "Global speed limit applied to {} active/waiting downloads",
        applied
    ))
}

pub async fn apply_download_speed_limit(gid: String, speed_limit: u64) -> Result<String, String> {
    let client = Aria2Client::new()?;
    let mut options = Map::new();
    options.insert("max-download-limit".to_string(), json!(speed_limit.to_string()));
    client.change_option(&gid, options).await?;
    Ok(format!("Speed limit applied to {}", gid))
}

/// Set (or clear) the per-download proxy on a live download and persist it.
pub async fn set_download_proxy(
    app: crate::ctx::AppHandle,
    gid: String,
    proxy: Option<PerDownloadProxy>,
) -> Result<String, String> {
    let client = Aria2Client::new()?;

    let mut options = Map::new();
    let mut stored: Option<String> = None;
    if let Some(p) = proxy {
        if p.enabled && p.proxy_type != "none" && !p.proxy_host.is_empty() {
            let scheme = if p.proxy_type == "socks5" { "socks5" } else { "http" };
            let proxy_url = format!("{}://{}:{}", scheme, p.proxy_host, p.proxy_port);
            options.insert("all-proxy".to_string(), json!(proxy_url));
            if !p.proxy_user.is_empty() {
                options.insert("all-proxy-user".to_string(), json!(p.proxy_user));
            }
            if !p.proxy_pass.is_empty() {
                options.insert("all-proxy-passwd".to_string(), json!(p.proxy_pass));
            }
            stored = if p.proxy_user.is_empty() && p.proxy_pass.is_empty() {
                Some(proxy_url)
            } else {
                Some(format!(
                    "{}://{}:{}@{}:{}",
                    scheme, p.proxy_user, p.proxy_pass, p.proxy_host, p.proxy_port
                ))
            };
        }
    }
    // Clear any previous per-download proxy options when disabled.
    if stored.is_none() {
        options.insert("all-proxy".to_string(), json!(""));
        options.insert("all-proxy-user".to_string(), json!(""));
        options.insert("all-proxy-passwd".to_string(), json!(""));
    }

    if !options.is_empty() {
        // Best-effort: the download may be finished/removed and only exist in
        // the DB (aria2 no longer holds the GID) â€” the setting must still be
        // persisted below.
        if let Err(e) = client.change_option(&gid, options).await {
            println!("[!] changeOption (per-download proxy) for {} failed: {}", gid, e);
        }
    }

    // Persist the change so it shows in the list/details across restarts.
    if let Ok(Some(row)) = crate::db::get_download_by_gid(app.clone(), gid.clone()) {
        let record = DownloadRecord {
            gid: row.get("gid").and_then(|v| v.as_str()).unwrap_or(&gid).to_string(),
            filename: row.get("filename").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            url: row.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            size: row.get("size").and_then(|v| v.as_str()).unwrap_or("0").to_string(),
            status: row.get("status").and_then(|v| v.as_str()).unwrap_or("active").to_string(),
            progress: row.get("progress").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            added_at: row.get("added_at").and_then(|v| v.as_i64()).unwrap_or(0),
            path: row.get("path").and_then(|v| v.as_str()).map(|s| s.to_string()),
            connections: row.get("connections").and_then(|v| v.as_i64()).map(|n| n as i32),
            source: row.get("source").and_then(|v| v.as_str()).map(|s| s.to_string()),
            ytdlp_token: row.get("ytdlp_token").and_then(|v| v.as_str()).map(|s| s.to_string()),
            proxy: stored,
            size_bytes: None,
        };
        let _ = crate::db::upsert_download(app, record);
    }

    Ok(format!("Proxy updated for {}", gid))
}

// â”€â”€ Query / control â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

pub async fn get_aria2_version() -> Result<Value, String> {
    let mut info = Aria2Client::new()?.get_version().await?;
    if let Some(cli_ver) = get_aria2_cli_version() {
        info["version"] = json!(cli_ver);
    }
    info["engine"] = json!("aria2-moonhunt");
    Ok(info)
}

/// Absolute path of the resolved aria2c binary (bundled sidecar or system fallback).
pub fn get_aria2_bin_path() -> Result<String, String> {
    let path = process::resolve_aria2c_bin()?;
    Ok(path.to_string_lossy().into_owned())
}

/// Open the folder containing the aria2c binary.
pub fn open_aria2_location() -> Result<String, String> {
    let exe_path = process::resolve_aria2c_bin()?;
    if !exe_path.exists() {
        return Err("aria2c not installed".to_string());
    }
    let target = exe_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| exe_path.clone());
    crate::util::open_path(&target)
        .map_err(|e| format!("Failed to open aria2 folder {}: {}", target.display(), e))?;
    Ok(format!("Opened aria2 folder: {}", target.display()))
}

pub async fn get_all_downloads() -> Result<Vec<Value>, String> {
    let client = Aria2Client::new()?;
    let (active, waiting, stopped) = futures_util::future::join3(
        client.tell_active(),
        client.tell_waiting(0, 100),
        client.tell_stopped(0, 1000),
    )
    .await;

    let mut all = Vec::new();
    all.extend(active?);
    all.extend(waiting?);
    all.extend(stopped?);
    Ok(all)
}

pub async fn get_download_details(gid: String) -> Result<Value, String> {
    // Try aria2 first (works for active/waiting/recently-stopped downloads)
    if let Ok(details) = Aria2Client::new()?.tell_status(&gid).await {
        return Ok(details);
    }
    // Fallback: construct from DB for completed/failed downloads that aria2
    // no longer remembers after restart.
    let conn = db()?;
    let mut stmt = conn
        .prepare("SELECT filename, url, size, status, path, connections, size_bytes, error_message FROM downloads WHERE gid = ?1")
        .map_err(|e| format!("DB query error: {}", e))?;
    stmt.query_row([&gid], |row| {
        let _filename: String = row.get(0)?;
        let url: String = row.get(1)?;
        let size: String = row.get(2)?;
        let status: String = row.get(3)?;
        let path: Option<String> = row.get(4)?;
        let connections: Option<i32> = row.get(5)?;
        let size_bytes: Option<u64> = row.get(6)?;
        let error_message: Option<String> = row.get(7)?;
        let bytes = size_bytes.unwrap_or(0);
        let bytes_str = if bytes > 0 { bytes.to_string() } else { String::new() };
        Ok(serde_json::json!({
            "status": status,
            "totalLength": if bytes > 0 { bytes.to_string() } else { size },
            "completedLength": if bytes > 0 && status == "complete" { bytes.to_string() } else { String::new() },
            "connections": connections.map(|c| c.to_string()).unwrap_or_default(),
            "errorMessage": error_message.unwrap_or_default(),
            "files": [{
                "path": path.unwrap_or_default(),
                "length": bytes_str.clone(),
                "completedLength": if status == "complete" { bytes_str } else { String::new() },
                "uris": [{ "uri": url, "status": "used" }]
            }]
        }))
    }).map_err(|e| format!("Download not found: {}", e))
}

pub async fn pause_download(app: crate::ctx::AppHandle, gid: String) -> Result<String, String> {
    println!("[>] Pause request: {}", gid);
    let is_reqwest = app
        .state()
        .active_reqwest_downloads
        .lock()
        .map(|s| s.contains(&gid))
        .unwrap_or(false);
    if is_reqwest {
        if let Ok(mut paused) = app.state().paused_reqwest_downloads.lock() {
            paused.insert(gid.clone());
        }
        let _ = app.emit(
            "download-live-log",
            &serde_json::json!({ "gid": gid, "text": "Pausing HTTP transfer..." }),
        );
        return Ok(gid);
    }
    let result = Aria2Client::new()?.pause(&gid).await?;
    println!("[✓] Paused successfully: {}", result);
    Ok(result)
}

pub async fn resume_download(app: crate::ctx::AppHandle, gid: String) -> Result<String, String> {
    if let Ok(Some(row)) = crate::db::get_download_by_gid(app.clone(), gid.clone()) {
        let source = row.get("source").and_then(|v| v.as_str()).unwrap_or("");
        let status = row.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if source == "reqwest" && status == "paused" {
            let already_active = app
                .state()
                .active_reqwest_downloads
                .lock()
                .map(|s| s.contains(&gid))
                .unwrap_or(false);
            if !already_active {
                if let Ok(mut paused) = app.state().paused_reqwest_downloads.lock() {
                    paused.remove(&gid);
                }
                if let Ok(mut cancelled) = app.state().cancelled_reqwest_downloads.lock() {
                    cancelled.remove(&gid);
                }
                let url = row.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let filename = row.get("filename").and_then(|v| v.as_str()).unwrap_or("download").to_string();
                let dir = row
                    .get("path")
                    .and_then(|v| v.as_str())
                    .and_then(|p| std::path::Path::new(p).parent())
                    .map(|p| p.to_string_lossy().to_string());
                if !url.is_empty() {
                    let app_clone = app.clone();
                    let gid_clone = gid.clone();
                    let headers = lookup_download_headers(&url);
                    std::thread::spawn(move || {
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .expect("Failed to create tokio runtime for reqwest resume");
                        rt.block_on(async {
                            let _ = reqwest_download(
                                app_clone,
                                Some(gid_clone),
                                url,
                                filename,
                                dir,
                                headers,
                                true,
                            )
                            .await;
                        });
                    });
                }
            }
            return Ok(gid);
        }
    }
    Aria2Client::new()?.unpause(&gid).await
}

pub async fn pause_all_downloads() -> Result<String, String> {
    let client = Aria2Client::new()?;
    let (active, waiting) = futures_util::future::join(
        client.tell_active(),
        client.tell_waiting(0, 100),
    )
    .await;
    let mut paused = 0u32;
    for item in active?.into_iter().chain(waiting?) {
        if let Some(gid) = item.get("gid").and_then(|g| g.as_str()) {
            if client.pause(gid).await.is_ok() {
                paused += 1;
            }
        }
    }
    println!("[~] Paused {} downloads (limit reached)", paused);
    Ok(format!("Paused {} downloads", paused))
}

fn default_add_options(
    filename: &str,
    connections: u32,
    dir: Option<&str>,
    max_retries: u32,
    retry_per_uri: u32,
    retry_wait: u32,
) -> Map<String, Value> {
    let mut options = Map::new();
    options.insert("out".to_string(), json!(filename));
    options.insert("split".to_string(), json!(connections.to_string()));
    options.insert("max-connection-per-server".to_string(), json!(connections.to_string()));
    options.insert("min-split-size".to_string(), json!("1M"));
    options.insert("allow-overwrite".to_string(), json!("false"));
    options.insert("auto-file-renaming".to_string(), json!("true"));
    // Retry settings â€” critical for unstable connections. aria2 uses TWO
    // different retry knobs and both matter:
    //   --max-tries (N): per-task hard ceiling (aria2 default: 5)
    //   --retry (N):     per-URI retries before trying next URI
    //                     (aria2 default: 1 â€” with 1 URL that means 1 attempt)
    options.insert("max-tries".to_string(), json!(max_retries.to_string()));
    options.insert("retry".to_string(), json!(retry_per_uri.to_string()));
    options.insert("retry-wait".to_string(), json!(retry_wait.to_string()));
    options.insert("timeout".to_string(), json!("120"));
    options.insert("connect-timeout".to_string(), json!("60"));
    options.insert("socket-timeout".to_string(), json!("120"));
    if let Some(d) = dir {
        if !d.trim().is_empty() {
            options.insert("dir".to_string(), json!(d));
        }
    }
    options
}

/// Build the options map for addDownload/confirmDownloadAction by loading
/// retry settings from the DB and delegating to `default_add_options`.
fn build_download_options(
    filename: &str,
    connections: u32,
    dir: Option<&str>,
) -> Map<String, Value> {
    let s = crate::db::load_settings_from_db().unwrap_or_default();
    default_add_options(filename, connections, dir, s.max_retries, s.retry_per_uri, s.retry_wait)
}

/// Inject per-download proxy options into an aria2 addUri/addTorrent options map.
/// Returns the serialized proxy string for the DB, or None when not enabled.
fn apply_per_download_proxy(options: &mut Map<String, Value>, proxy: Option<&PerDownloadProxy>) -> Option<String> {
    let proxy = proxy?.clone();
    if !proxy.enabled || proxy.proxy_type == "none" || proxy.proxy_host.is_empty() {
        return None;
    }
    let scheme = if proxy.proxy_type == "socks5" { "socks5" } else { "http" };
    let proxy_url = format!("{}://{}:{}", scheme, proxy.proxy_host, proxy.proxy_port);
    options.insert("all-proxy".to_string(), json!(proxy_url));
    if !proxy.proxy_user.is_empty() {
        options.insert("all-proxy-user".to_string(), json!(proxy.proxy_user));
    }
    if !proxy.proxy_pass.is_empty() {
        options.insert("all-proxy-passwd".to_string(), json!(proxy.proxy_pass));
    }
    if proxy.proxy_user.is_empty() && proxy.proxy_pass.is_empty() {
        Some(proxy_url)
    } else {
        Some(format!(
            "{}://{}:{}@{}:{}",
            scheme, proxy.proxy_user, proxy.proxy_pass, proxy.proxy_host, proxy.proxy_port
        ))
    }
}

/// `header` option list for aria2: the extension's headers minus `protocol`,
/// plus a browser UA when it didn't send one (the old
/// `confirm_download_action` merge, shared with `add_download`).
pub fn build_header_list(headers: &std::collections::HashMap<String, String>) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    let mut has_ua = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("protocol") {
            continue;
        }
        list.push(format!("{k}: {v}"));
        if k.eq_ignore_ascii_case("user-agent") {
            has_ua = true;
        }
    }
    if !has_ua {
        list.push("User-Agent: Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36".to_string());
    }
    list
}

fn url_path_ends_with_torrent(url: &str) -> bool {
    let base = url.split(['?', '#']).next().unwrap_or(url).trim();
    base.to_lowercase().ends_with(".torrent")
}

pub fn is_torrent_url_or_name(url: &str, filename: Option<&str>) -> bool {
    url_path_ends_with_torrent(url)
        || filename
            .map(|f| f.trim().to_lowercase().ends_with(".torrent"))
            .unwrap_or(false)
}

fn should_probe_for_torrent(url: &str, filename: Option<&str>) -> bool {
    is_torrent_url_or_name(url, filename) || url.to_lowercase().contains("torrent")
}

fn extract_cd_torrent_filename(cd: &str) -> Option<String> {
    for part in cd.split(';') {
        let trimmed = part.trim();
        let lower = trimmed.to_lowercase();
        if let Some(rest) = lower.strip_prefix("filename*=") {
            let _ = rest;
            let raw = trimmed.splitn(2, '=').nth(1)?.trim();
            let val = raw.split("''").nth(1).unwrap_or(raw).trim_matches('"');
            let decoded = url_decode(val).map(|c| c.into_owned()).unwrap_or_else(|_| val.to_string());
            if !decoded.is_empty() {
                return Some(decoded);
            }
        } else if lower.starts_with("filename=") {
            let raw = trimmed.splitn(2, '=').nth(1)?.trim().trim_matches('"');
            if !raw.is_empty() {
                return Some(raw.to_string());
            }
        }
    }
    None
}

/// Fetch an HTTP(S) `.torrent` URL to a temporary `.torrent` file if the
/// response is actually a BitTorrent metadata file (by URL, filename,
/// `Content-Type: application/x-bittorrent`, or `Content-Disposition`).
pub async fn fetch_torrent_to_temp(
    app: &crate::ctx::AppHandle,
    url: &str,
    filename: Option<&str>,
    headers: Option<&std::collections::HashMap<String, String>>,
    proxy: Option<&PerDownloadProxy>,
) -> Result<Option<std::path::PathBuf>, String> {
    let global_proxy = app
        .state()
        .proxy_settings
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default();

    let (proxy_url, proxy_user, proxy_pass) = match proxy {
        Some(p) if p.enabled && p.proxy_type != "none" && !p.proxy_host.is_empty() => {
            let scheme = if p.proxy_type == "socks5" { "socks5" } else { "http" };
            (
                format!("{}://{}:{}", scheme, p.proxy_host, p.proxy_port),
                p.proxy_user.clone(),
                p.proxy_pass.clone(),
            )
        }
        Some(p) if !p.enabled || p.proxy_type == "none" => (String::new(), String::new(), String::new()),
        _ if global_proxy.proxy_type != "none" && !global_proxy.proxy_host.is_empty() => {
            let scheme = if global_proxy.proxy_type == "socks5" { "socks5" } else { "http" };
            (
                format!("{}://{}:{}", scheme, global_proxy.proxy_host, global_proxy.proxy_port),
                global_proxy.proxy_user.clone(),
                global_proxy.proxy_pass.clone(),
            )
        }
        _ => (String::new(), String::new(), String::new()),
    };

    let mut builder = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36")
        .danger_accept_invalid_certs(!global_proxy.verify_ssl);

    if !proxy_url.is_empty() {
        let mut req_proxy = reqwest::Proxy::all(&proxy_url)
            .map_err(|e| format!("Invalid proxy URL: {}", e))?;
        if !proxy_user.is_empty() {
            req_proxy = req_proxy.basic_auth(&proxy_user, &proxy_pass);
        }
        builder = builder.proxy(req_proxy);
    }

    if let Some(hdrs) = headers {
        let mut hdr_map = reqwest::header::HeaderMap::new();
        for (k, v) in hdrs {
            if k.eq_ignore_ascii_case("protocol") || k.eq_ignore_ascii_case("user-agent") {
                continue;
            }
            if let (Ok(name), Ok(val)) = (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                hdr_map.insert(name, val);
            }
        }
        builder = builder.default_headers(hdr_map);
    }

    let client = builder
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))?;

    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch .torrent: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {} while fetching .torrent", resp.status()));
    }

    let final_url = resp.url().to_string();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    let content_disposition = resp
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let cd_name = extract_cd_torrent_filename(&content_disposition);

    let looks_like_torrent = is_torrent_url_or_name(url, filename)
        || url_path_ends_with_torrent(&final_url)
        || content_type.contains("application/x-bittorrent")
        || content_type.contains("application/x-torrent")
        || cd_name
            .as_deref()
            .map(|n| n.to_lowercase().ends_with(".torrent"))
            .unwrap_or(false);

    if !looks_like_torrent {
        return Ok(None);
    }

    const MAX_TORRENT_BYTES: u64 = 16 * 1024 * 1024;
    if let Some(len) = resp.content_length() {
        if len > MAX_TORRENT_BYTES {
            return Ok(None);
        }
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed to read .torrent response: {}", e))?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_TORRENT_BYTES || !bytes.starts_with(b"d") {
        return Err("Downloaded file is not a valid .torrent metadata file".to_string());
    }

    let raw_name = cd_name
        .or_else(|| {
            filename
                .map(|f| f.trim().to_string())
                .filter(|f| f.to_lowercase().ends_with(".torrent"))
        })
        .unwrap_or_else(|| extract_filename_from_url(&final_url));
    let mut clean_name = sanitize_filename(&raw_name);
    if !clean_name.to_lowercase().ends_with(".torrent") {
        clean_name.push_str(".torrent");
    }

    let temp_dir = std::env::temp_dir().join(format!("moonhunt-torrent-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("Failed to create temp dir for .torrent: {}", e))?;
    let temp_path = temp_dir.join(clean_name);
    std::fs::write(&temp_path, &bytes)
        .map_err(|e| format!("Failed to write temp .torrent: {}", e))?;

    Ok(Some(temp_path))
}

pub async fn add_download(
    app: crate::ctx::AppHandle,
    url: String,
    filename: Option<String>,
    connections: Option<u32>,
    dir: Option<String>,
    schedule: Option<DownloadSchedule>,
    proxy: Option<PerDownloadProxy>,
    // Headers forwarded by the browser extension (cookies/UA of the source
    // site). Mirrors `confirm_download_action`'s header handling.
    headers: Option<std::collections::HashMap<String, String>>,
    resume: Option<bool>,
) -> Result<String, String> {
    let download_url = decode_thunder_url(&url).unwrap_or_else(|| url.clone());
    if download_url.trim().to_lowercase().starts_with("magnet:") {
        return add_torrent(Some(download_url), None, dir, None).await;
    }
    let thunder_tail = decode_thunder_url(&url).map(|_| {
        url.get("thunder://".len()..)
            .unwrap_or("")
            .trim()
            .to_string()
    });

    let filename = match filename {
        Some(f) if !f.trim().is_empty() => {
            let f = f.trim().to_string();
            let looks_auto = f == url
                || f == "download"
                || f.contains("://")
                || thunder_tail.as_deref() == Some(f.as_str());
            if looks_auto {
                extract_filename_from_url(&download_url)
            } else {
                f
            }
        }
        _ => extract_filename_from_url(&download_url),
    };
    let filename = url_decode(&filename)
        .map(|c| c.to_string())
        .unwrap_or_else(|_| filename.clone());
    let filename = sanitize_filename(&filename);

    let effective_dir = if let Some(ref d) = dir {
        if !d.trim().is_empty() {
            d.clone()
        } else {
            default_download_dir()?
        }
    } else {
        default_download_dir()?
    };
    std::fs::create_dir_all(&effective_dir)
        .map_err(|e| format!("Failed to create download folder: {}", e))?;
    let is_duplicate = std::path::Path::new(&effective_dir)
        .join(&filename)
        .exists();

    let connections = connections.unwrap_or(1).max(1);

    // Extra headers (browser-extension cookies/UA).
    let extra_headers: Vec<String> = headers.as_ref().map(build_header_list).unwrap_or_default();

    if schedule.is_none() && should_probe_for_torrent(&download_url, Some(&filename)) {
        match fetch_torrent_to_temp(&app, &download_url, Some(&filename), headers.as_ref(), proxy.as_ref()).await {
            Ok(Some(temp_path)) => {
                let res = add_torrent(
                    None,
                    Some(temp_path.to_string_lossy().into_owned()),
                    Some(effective_dir.clone()),
                    None,
                )
                .await;
                let _ = std::fs::remove_file(&temp_path);
                if let Some(parent) = temp_path.parent() {
                    let _ = std::fs::remove_dir(parent);
                }
                return res;
            }
            Ok(None) => {}
            Err(e) if is_torrent_url_or_name(&download_url, Some(&filename)) => {
                return Err(e);
            }
            Err(e) => {
                println!("[~] Torrent probe skipped for {}: {}", download_url, e);
            }
        }
    }

    println!(
        "[~] URL: {} | Filename: {} | Connections: {} | Duplicate: {}",
        download_url, filename, connections, is_duplicate
    );

    let mut options = build_download_options(&filename, connections, Some(&effective_dir));
    let proxy_db = apply_per_download_proxy(&mut options, proxy.as_ref());
    if let Some(p) = &proxy_db {
        println!("[~] Per-download proxy set: {}", p);
    }
    if resume.unwrap_or(false) {
        options.insert("continue".to_string(), json!("true"));
        options.insert("allow-overwrite".to_string(), json!("true"));
        println!("[~] Resuming download â€” server confirmed same content");
    }
    if !extra_headers.is_empty() {
        options.insert("header".to_string(), json!(extra_headers));
        // Remember the source-site cookies/UA so the poller's reqwest fallback
        // keeps them when aria2's transfer fails (the same store
        // `confirm_download_action` fills). Keyed by the URI aria2 reports
        // back (`download_url`), which is what `lookup_download_headers` sees.
        if let Some(hdrs) = headers.as_ref() {
            let mut map = get_download_headers();
            if map.is_none() {
                *map = Some(HashMap::new());
            }
            let mut filtered = hdrs.clone();
            filtered.retain(|k, _| !k.eq_ignore_ascii_case("protocol"));
            map.as_mut().unwrap().insert(download_url.clone(), filtered);
        }
    }
    // aria2c does not support SOCKS5 proxies — route SOCKS5 downloads directly
    // through reqwest_download instead of letting aria2 hang at "Waiting for response".
    let use_socks5 = match proxy.as_ref() {
        Some(p) if p.enabled && p.proxy_type != "none" => {
            p.proxy_type == "socks5" && !p.proxy_host.is_empty()
        }
        _ => app
            .state()
            .proxy_settings
            .lock()
            .map(|s| s.proxy_type == "socks5" && !s.proxy_host.is_empty())
            .unwrap_or(false),
    };
    if use_socks5 && schedule.is_none() {
        let gid = format!("reqwest-{}", uuid::Uuid::new_v4());
        // Auto-rename if a fresh download collides with an existing file on disk.
        let mut final_name = filename.clone();
        if !resume.unwrap_or(false) && std::path::Path::new(&effective_dir).join(&final_name).exists() {
            let p = std::path::Path::new(&filename);
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(&filename);
            let ext = p.extension().and_then(|s| s.to_str());
            for i in 1..=100 {
                let candidate = match ext {
                    Some(e) if !e.is_empty() => format!("{stem} ({i}).{e}"),
                    _ => format!("{stem} ({i})"),
                };
                if !std::path::Path::new(&effective_dir).join(&candidate).exists() {
                    final_name = candidate;
                    break;
                }
            }
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        if let Ok(mut set) = app.state().active_reqwest_downloads.lock() {
            set.insert(gid.clone());
        }
        let record = DownloadRecord {
            gid: gid.clone(),
            filename: final_name.clone(),
            url: download_url.clone(),
            size: "0".to_string(),
            status: "active".to_string(),
            progress: 0,
            added_at: now_ms,
            path: Some(std::path::Path::new(&effective_dir).join(&final_name).to_string_lossy().to_string()),
            connections: Some(1),
            source: Some("reqwest".to_string()),
            ytdlp_token: None,
            proxy: proxy_db.clone(),
            size_bytes: None,
        };
        let _ = crate::db::upsert_download(app.clone(), record);
        let app_clone = app.clone();
        let gid_clone = gid.clone();
        let url_clone = download_url.clone();
        let fname_clone = final_name;
        let dir_clone = Some(effective_dir.clone());
        let hdrs_clone = headers.clone();
        let do_resume = resume.unwrap_or(false);
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("Failed to create tokio runtime for SOCKS5 download");
            rt.block_on(async {
                let _ = reqwest_download(
                    app_clone,
                    Some(gid_clone),
                    url_clone,
                    fname_clone,
                    dir_clone,
                    hdrs_clone,
                    do_resume,
                )
                .await;
            });
        });
        return Ok(json!({"gid": gid, "duplicate": is_duplicate}).to_string());
    }

    let client = Aria2Client::new()?;
    let gid = client.add_uri(&[download_url.clone()], options).await?;

    // Persist the record at add time so per-download settings (proxy) survive
    // for active downloads, not only on terminal state.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let record = DownloadRecord {
        gid: gid.clone(),
        filename: filename.clone(),
        url: download_url.clone(),
        size: "0".to_string(),
        status: "active".to_string(),
        progress: 0,
        added_at: now_ms,
        path: Some(effective_dir.clone()),
        connections: Some(connections as i32),
        source: Some("aria2".to_string()),
        ytdlp_token: None,
        proxy: proxy_db.clone(),
        size_bytes: None,
    };
    if let Err(e) = crate::db::upsert_download(app, record) {
        println!("[!] Failed to persist new download record: {}", e);
    }

    if let Some(mut sched) = schedule {
        sched.download_gid = Some(gid.clone());
        let _ = crate::db::create_schedule(sched);
    }

    Ok(json!({"gid": gid, "duplicate": is_duplicate}).to_string())
}

/// Add a BitTorrent download â€” magnet link or .torrent file.
///
/// - `magnet`: a `magnet:?xt=urn:btih:...` URI â†’ passed to `aria2.addUri`
///   (aria2 resolves the DHT/tracker swarm natively).
/// - `torrent_path`: absolute path to a `.torrent` file â†’ read + base64-encode
///   the content and call `aria2.addTorrent` with the download dir option.
pub async fn add_torrent(
    magnet: Option<String>,
    torrent_path: Option<String>,
    dir: Option<String>,
    selected_files: Option<Vec<u32>>,
) -> Result<String, String> {
    use base64::Engine as _;

    let effective_dir = if let Some(ref d) = dir {
        if !d.trim().is_empty() {
            d.clone()
        } else {
            default_download_dir()?
        }
    } else {
        default_download_dir()?
    };

    let client = Aria2Client::new()?;

    // Magnet link â†’ addUri (aria2 treats it as a BitTorrent magnet)
    if let Some(m) = magnet {
        let m = m.trim().to_string();
        if m.is_empty() {
            return Err("Magnet link cannot be empty".to_string());
        }
        if !m.to_lowercase().starts_with("magnet:") {
            return Err("Not a valid magnet link (must start with magnet:)".to_string());
        }
        println!("[~] Adding magnet: {} -> {}", m, effective_dir);
        std::fs::create_dir_all(&effective_dir)
            .map_err(|e| format!("Failed to create download folder: {}", e))?;

        let mut options = Map::new();
        options.insert("dir".to_string(), json!(effective_dir));
        // Magnet + file selection: aria2 can't select files before metadata
        // is fetched, so this is only honored for .torrent files.
        let mut gid = client.add_uri(&[m.clone()], options.clone()).await?;
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        if let Ok(st) = client.tell_status(&gid).await {
            if st["status"].as_str() == Some("error") && st["errorCode"].as_str() == Some("12") {
                let err_msg = st["errorMessage"].as_str().unwrap_or("");
                let hash = err_msg
                    .split_whitespace()
                    .find(|w| w.len() == 40 && w.chars().all(|c| c.is_ascii_hexdigit()))
                    .map(|s| s.to_lowercase());
                let _ = client.remove_download_result(&gid).await;
                let mut cleared_stopped = false;
                if let (Some(h), Ok(stopped)) = (&hash, client.tell_stopped(0, 200).await) {
                    for item in stopped {
                        if item["infoHash"].as_str().map(|s| s.to_lowercase()) == Some(h.clone()) {
                            if let Some(old_gid) = item["gid"].as_str() {
                                if client.remove_download_result(old_gid).await.is_ok() {
                                    cleared_stopped = true;
                                }
                            }
                        }
                    }
                }
                if cleared_stopped {
                    gid = client.add_uri(&[m], options).await?;
                } else {
                    return Err("This magnet/torrent is already in your download queue".to_string());
                }
            }
        }
        println!("[✓] Magnet added, GID: {}", gid);
        return Ok(json!({"gid": gid, "type": "magnet"}).to_string());
    }

    // .torrent file â†’ read + base64 â†’ addTorrent
    if let Some(p) = torrent_path {
        let p = p.trim().to_string();
        if p.is_empty() {
            return Err("Torrent file path cannot be empty".to_string());
        }
        let path = std::path::Path::new(&p);
        if !path.exists() {
            return Err(format!("Torrent file not found: {}", p));
        }
        let bytes = std::fs::read(path)
            .map_err(|e| format!("Failed to read torrent file {}: {}", p, e))?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        println!("[~] Adding .torrent {} ({} bytes) -> {}", p, bytes.len(), effective_dir);
        std::fs::create_dir_all(&effective_dir)
            .map_err(|e| format!("Failed to create download folder: {}", e))?;

        let mut options = Map::new();
        options.insert("dir".to_string(), json!(effective_dir));
        // Restrict to selected files if a subset was chosen (aria2 select-file,
        // 1-based indices). When null, all files download.
        if let Some(files) = selected_files {
            if files.is_empty() {
                return Err("Select at least one file to download from the torrent".to_string());
            }
            let sel = files
                .iter()
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(",");
            options.insert("select-file".to_string(), json!(sel));
            println!("[~] select-file={}", sel);
        }
        let mut gid = client.add_torrent(&b64, &[], options.clone()).await?;
        // aria2 may immediately mark the added torrent as:
        // - errorCode=12 ("InfoHash ... is already registered.") when a prior
        //   completed/failed entry with the same infoHash is in stopped cache.
        // - errorCode=13 ("File ... exists, but a control file(*.aria2) does not exist.")
        //   when a leftover file sits at the destination without a .aria2 control file.
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        for _attempt in 0..2 {
            let Ok(st) = client.tell_status(&gid).await else { break };
            if st["status"].as_str() != Some("error") {
                break;
            }
            match st["errorCode"].as_str() {
                Some("12") => {
                    let err_msg = st["errorMessage"].as_str().unwrap_or("");
                    let hash = err_msg
                        .split_whitespace()
                        .find(|w| w.len() == 40 && w.chars().all(|c| c.is_ascii_hexdigit()))
                        .map(|s| s.to_lowercase());
                    let _ = client.remove_download_result(&gid).await;
                    let mut cleared_stopped = false;
                    if let (Some(h), Ok(stopped)) = (&hash, client.tell_stopped(0, 200).await) {
                        for item in stopped {
                            if item["infoHash"].as_str().map(|s| s.to_lowercase()) == Some(h.clone()) {
                                if let Some(old_gid) = item["gid"].as_str() {
                                    if client.remove_download_result(old_gid).await.is_ok() {
                                        cleared_stopped = true;
                                    }
                                }
                            }
                        }
                    }
                    if cleared_stopped {
                        gid = client.add_torrent(&b64, &[], options.clone()).await?;
                        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                    } else {
                        return Err("This torrent is already in your download queue".to_string());
                    }
                }
                Some("13") => {
                    let _ = client.remove_download_result(&gid).await;
                    options.insert("allow-overwrite".to_string(), json!("true"));
                    gid = client.add_torrent(&b64, &[], options.clone()).await?;
                    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                }
                _ => break,
            }
        }
        println!("[✓] Torrent added, GID: {}", gid);
        return Ok(json!({"gid": gid, "type": "torrent"}).to_string());
    }

    Err("Provide either a magnet link or a .torrent file".to_string())
}

/// Parse a .torrent file and return the list of contained files (name + size).
/// Uses a minimal bencode parser â€” no external crate needed.
pub fn parse_torrent_files(torrent_path: String) -> Result<Vec<serde_json::Value>, String> {
    let path = std::path::Path::new(&torrent_path);
    if !path.exists() {
        return Err(format!("Torrent file not found: {}", torrent_path));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Failed to read torrent file {}: {}", torrent_path, e))?;

    // Minimal bencode parser: we only need to walk the top-level dict and find
    // "name" / "files" keys (multi-file) or "name" + "length" (single-file).
    fn parse_bencode(data: &[u8], pos: &mut usize, depth: usize) -> Result<serde_json::Value, String> {
        if depth > 128 {
            return Err("Torrent nesting depth limit exceeded".to_string());
        }
        if *pos >= data.len() {
            return Err("Unexpected end of torrent data".to_string());
        }
        match data[*pos] {
            b'i' => {
                *pos += 1;
                let start = *pos;
                while *pos < data.len() && data[*pos] != b'e' {
                    *pos += 1;
                }
                if *pos >= data.len() {
                    return Err("Unterminated integer in torrent".to_string());
                }
                let s = std::str::from_utf8(&data[start..*pos])
                    .map_err(|_| "Invalid integer in torrent".to_string())?;
                *pos += 1; // consume 'e'
                Ok(serde_json::Value::from(s.parse::<i64>().map_err(|_| "Invalid integer value".to_string())?))
            }
            b'l' => {
                *pos += 1;
                let mut arr = Vec::new();
                while *pos < data.len() && data[*pos] != b'e' {
                    arr.push(parse_bencode(data, pos, depth + 1)?);
                }
                if *pos >= data.len() {
                    return Err("Unterminated list in torrent".to_string());
                }
                *pos += 1; // consume 'e'
                Ok(serde_json::Value::Array(arr))
            }
            b'd' => {
                *pos += 1;
                let mut map = serde_json::Map::new();
                while *pos < data.len() && data[*pos] != b'e' {
                    let key = parse_bencode(data, pos, depth + 1)?;
                    let val = parse_bencode(data, pos, depth + 1)?;
                    if let Some(k) = key.as_str() {
                        map.insert(k.to_string(), val);
                    }
                }
                if *pos >= data.len() {
                    return Err("Unterminated dict in torrent".to_string());
                }
                *pos += 1; // consume 'e'
                Ok(serde_json::Value::Object(map))
            }
            b'0'..=b'9' => {
                let start = *pos;
                while *pos < data.len() && data[*pos] != b':' {
                    *pos += 1;
                }
                if *pos >= data.len() {
                    return Err("Unterminated string length in torrent".to_string());
                }
                let len_str = std::str::from_utf8(&data[start..*pos])
                    .map_err(|_| "Invalid string length".to_string())?;
                let len: usize = len_str.parse().map_err(|_| "Invalid string length value".to_string())?;
                *pos += 1; // consume ':'
                let end = pos.checked_add(len).ok_or("String length overflow in torrent")?;
                if end > data.len() {
                    return Err("String length exceeds torrent data".to_string());
                }
                let s = &data[*pos..end];
                *pos = end;
                // Try UTF-8; if not valid, fall back to hex/escaped
                match std::str::from_utf8(s) {
                    Ok(utf) => Ok(serde_json::Value::String(utf.to_string())),
                    Err(_) => Ok(serde_json::Value::String(format!("<binary {} bytes>", s.len()))),
                }
            }
            _ => Err(format!("Unexpected byte in torrent: {}", data[*pos])),
        }
    }

    let mut pos = 0usize;
    let root = parse_bencode(&bytes, &mut pos, 0)?;
    let info = root.get("info").ok_or("No info dict in torrent")?;

    let mut files: Vec<serde_json::Value> = Vec::new();

    // Multi-file torrent: info.files = [{ path: [...], length: N }, ...]
    if let Some(file_list) = info.get("files").and_then(|v| v.as_array()) {
        let base_name = info.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        for f in file_list {
            let path_parts: Vec<String> = f
                .get("path")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|p| p.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let rel = if base_name.is_empty() {
                path_parts.join("/")
            } else {
                std::path::Path::new(&base_name)
                    .join(path_parts.join("/"))
                    .to_string_lossy()
                    .to_string()
            };
            let len = f.get("length").and_then(|v| v.as_i64()).unwrap_or(0);
            files.push(serde_json::json!({ "path": rel, "size": len }));
        }
    } else {
        // Single-file torrent: info.name + info.length
        let name = info.get("name").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
        let len = info.get("length").and_then(|v| v.as_i64()).unwrap_or(0);
        files.push(serde_json::json!({ "path": name, "size": len }));
    }

    Ok(files)
}

fn default_download_dir() -> Result<String, String> {
    let conn = db()?;
    let mut stmt = conn
        .prepare("SELECT value FROM settings WHERE key = 'download_location'")
        .map_err(|e| format!("Query error: {}", e))?;
    let d: String = stmt
        .query_row([], |row| row.get(0))
        .unwrap_or_else(|_| {
            dirs::download_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| "Downloads".to_string())
        });
    Ok(d)
}

pub async fn confirm_download_action(
    app: crate::ctx::AppHandle,
    url: String,
    filename: String,
    connections: Option<u32>,
    dir: Option<String>,
    headers: Option<std::collections::HashMap<String, String>>,
    proxy: Option<PerDownloadProxy>,
) -> Result<String, String> {
    let connections = connections.unwrap_or(1).max(1);

    let download_url = decode_thunder_url(&url).unwrap_or_else(|| url.clone());
    let thunder_tail = decode_thunder_url(&url).map(|_| {
        url.get("thunder://".len()..)
            .unwrap_or("")
            .trim()
            .to_string()
    });

    let filename = if filename.trim().is_empty()
        || filename.trim() == url
        || filename.trim() == "download"
        || filename.contains("://")
        || thunder_tail.as_deref() == Some(filename.trim())
    {
        extract_filename_from_url(&download_url)
    } else {
        filename
    };

    // Decode URL-encoded filenames returned by provider APIs
    let filename = url_decode(&filename)
        .map(|c| c.to_string())
        .unwrap_or_else(|_| filename.clone());
    // Strip path separators / illegal characters (mirrors add_download) so a
    // server-provided Content-Disposition name can never escape the target dir.
    let filename = sanitize_filename(&filename);

    let effective_dir = if let Some(ref d) = dir {
        if !d.trim().is_empty() {
            d.clone()
        } else {
            default_download_dir()?
        }
    } else {
        default_download_dir()?
    };
    std::fs::create_dir_all(&effective_dir)
        .map_err(|e| format!("Failed to create download folder: {}", e))?;

    // Merge headers from the browser extension
    let mut options = build_download_options(&filename, connections, Some(&effective_dir));
    let proxy_db = apply_per_download_proxy(&mut options, proxy.as_ref());
    if let Some(p) = &proxy_db {
        println!("[confirm_download_action] Per-download proxy set: {}", p);
    }

    if let Some(hdrs) = headers {
        if !hdrs.is_empty() {
            let header_list = build_header_list(&hdrs);
            println!("[confirm_download_action] Passing {} headers to aria2: {:?}", header_list.len(), header_list);
            options.insert("header".to_string(), json!(header_list));
            // Store headers for reqwest retry fallback
            {
                let mut map = get_download_headers();
                if map.is_none() { *map = Some(HashMap::new()); }
                let mut filtered = hdrs.clone();
                filtered.retain(|k, _| !k.eq_ignore_ascii_case("protocol"));
                map.as_mut().unwrap().insert(url.clone(), filtered);
            }
        } else {
            println!("[confirm_download_action] No headers to pass to aria2");
        }
    } else {
        println!("[confirm_download_action] headers=None â€” no headers will be sent to aria2");
    }

    let client = Aria2Client::new()?;

    println!("[>] Adding download from extension: {} as {}", download_url, filename);
    let gid = client.add_uri(&[download_url], options).await?;

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let record = DownloadRecord {
        gid: gid.clone(),
        filename: filename.clone(),
        url: url.clone(),
        size: "0".to_string(),
        status: "active".to_string(),
        progress: 0,
        added_at: now_ms,
        path: Some(effective_dir.clone()),
        connections: Some(connections as i32),
        source: Some("aria2".to_string()),
        ytdlp_token: None,
        proxy: proxy_db,
        size_bytes: None,
    };
    if let Err(e) = crate::db::upsert_download(app, record) {
        println!("[!] Failed to persist confirm download record: {}", e);
    }

    println!("[âœ“] Download added successfully: {}", gid);
    Ok(gid)
}

/// Stop seeding a completed BitTorrent transfer without deleting its files.
/// Persists the completed row to the DB and clears the active seeder in aria2.
pub async fn stop_seeding(app: crate::ctx::AppHandle, gid: String) -> Result<String, String> {
    let client = Aria2Client::new()?;
    let status_val = client.tell_status(&gid).await.ok();

    let mut filename = status_val
        .as_ref()
        .and_then(|v| {
            v.get("bittorrent")
                .and_then(|b| b.get("info"))
                .and_then(|i| i.get("name"))
                .and_then(|n| n.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    v.get("files")
                        .and_then(|f| f.as_array())
                        .and_then(|a| a.first())
                        .and_then(|f| f.get("path"))
                        .and_then(|p| p.as_str())
                        .and_then(|p| std::path::Path::new(p).file_name().and_then(|n| n.to_str()))
                })
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let path = status_val
        .as_ref()
        .and_then(|v| {
            v.get("files")
                .and_then(|f| f.as_array())
                .and_then(|a| a.first())
                .and_then(|f| f.get("path"))
                .and_then(|p| p.as_str())
                .map(str::to_owned)
        });
    let total = status_val
        .as_ref()
        .and_then(|v| v.get("totalLength"))
        .and_then(|v| v.as_str().and_then(|s| s.parse::<u64>().ok()).or_else(|| v.as_u64()))
        .unwrap_or(0);
    let mut url = status_val
        .as_ref()
        .and_then(|v| {
            v.get("files")
                .and_then(|f| f.as_array())
                .and_then(|a| a.first())
                .and_then(|f| f.get("uris"))
                .and_then(|u| u.as_array())
                .and_then(|u| u.first())
                .and_then(|u| u.get("uri"))
                .and_then(|s| s.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_default();
    if url.is_empty() {
        if let Some(hash) = status_val
            .as_ref()
            .and_then(|v| v.get("infoHash"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            url = format!("magnet:?xt=urn:btih:{hash}");
        }
    }
    let existing = crate::db::get_download_by_gid(app.clone(), gid.clone())
        .ok()
        .flatten();
    let rec_str = |key: &str| -> Option<String> {
        existing
            .as_ref()
            .and_then(|r| r.get(key))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    if filename.is_empty() {
        filename = rec_str("filename").unwrap_or_else(|| gid.clone());
    }

    // Stop seeding in aria2 (files stay untouched on disk) and remove from
    // aria2's stopped cache so it doesn't show as "removed".
    let target_hash = extract_btih_hash(&url, status_val.as_ref());
    let _ = client.remove(&gid).await;
    let _ = client.remove_download_result(&gid).await;
    if let Some(ref hash) = target_hash {
        if let Ok(active) = client.tell_active().await {
            for item in active {
                let ih = item.get("infoHash").and_then(|v| v.as_str()).unwrap_or("");
                if ih.eq_ignore_ascii_case(hash) {
                    if let Some(other_gid) = item.get("gid").and_then(|v| v.as_str()) {
                        let _ = client.remove(other_gid).await;
                        let _ = client.remove_download_result(other_gid).await;
                    }
                }
            }
        }
        if let Ok(waiting) = client.tell_waiting(0, 50).await {
            for item in waiting {
                let ih = item.get("infoHash").and_then(|v| v.as_str()).unwrap_or("");
                if ih.eq_ignore_ascii_case(hash) {
                    if let Some(other_gid) = item.get("gid").and_then(|v| v.as_str()) {
                        let _ = client.remove(other_gid).await;
                        let _ = client.remove_download_result(other_gid).await;
                    }
                }
            }
        }
    }

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let added_at = existing
        .as_ref()
        .and_then(|r| r.get("added_at"))
        .and_then(|v| v.as_i64())
        .filter(|t| *t > 0)
        .unwrap_or(now_ms);
    let final_url = if url.is_empty() {
        rec_str("url").unwrap_or_default()
    } else {
        url
    };
    let final_path = path.or_else(|| rec_str("path"));
    let size_str = crate::util::format_bytes(total);
    let record = DownloadRecord {
        gid: gid.clone(),
        filename: filename.clone(),
        url: final_url.clone(),
        size: size_str.clone(),
        status: "complete".to_string(),
        progress: 100,
        added_at,
        path: final_path.clone(),
        connections: Some(1),
        source: Some("torrent".to_string()),
        ytdlp_token: None,
        proxy: None,
        size_bytes: Some(total),
    };
    crate::db::upsert_download(app.clone(), record)?;
    let _ = app.emit(
        "download-live-log",
        &serde_json::json!({ "gid": gid, "text": "" }),
    );
    let _ = app.emit(
        "download-progress",
        &serde_json::json!({
            "gid": gid,
            "filename": filename,
            "url": final_url,
            "path": final_path.unwrap_or_default(),
            "status": "complete",
            "totalLength": total.to_string(),
            "completedLength": total.to_string(),
            "downloadSpeed": "0",
            "uploadSpeed": "0",
            "progress": 100,
            "size": size_str,
            "sizeBytes": total,
            "isTorrent": true,
        }),
    );
    Ok("Seeding stopped".to_string())
}

static SEEDING_HANDOFFS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, Value>>,
> = std::sync::OnceLock::new();

pub(crate) fn seeding_handoffs(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, Value>> {
    SEEDING_HANDOFFS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Extract a 40-char hex BitTorrent infoHash from an aria2 status object or a `magnet:` URI.
fn extract_btih_hash(url: &str, status_val: Option<&Value>) -> Option<String> {
    if let Some(h) = status_val
        .and_then(|v| v.get("infoHash"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(h.to_ascii_lowercase());
    }
    let lower = url.to_ascii_lowercase();
    let idx = lower.find("xt=urn:btih:")?;
    let rest = &url[idx + "xt=urn:btih:".len()..];
    let raw = rest.split('&').next().unwrap_or("").trim();
    if raw.len() == 40 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(raw.to_ascii_lowercase())
    } else {
        None
    }
}

/// Start seeding an already-completed BitTorrent download from its existing
/// files on disk without re-downloading.
pub async fn seed_torrent(app: crate::ctx::AppHandle, gid: String) -> Result<String, String> {
    use base64::Engine as _;

    let client = Aria2Client::new()?;
    let record = crate::db::get_download_by_gid(app.clone(), gid.clone())
        .ok()
        .flatten();
    let status_val = client.tell_status(&gid).await.ok();

    let mut url = record
        .as_ref()
        .and_then(|r| r.get("url").and_then(|u| u.as_str()))
        .unwrap_or("")
        .to_string();
    if url.is_empty() {
        if let Some(ref st) = status_val {
            url = st
                .get("files")
                .and_then(|f| f.as_array())
                .and_then(|a| a.first())
                .and_then(|f| f.get("uris"))
                .and_then(|u| u.as_array())
                .and_then(|u| u.first())
                .and_then(|u| u.get("uri"))
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string();
            if url.is_empty() {
                if let Some(hash) = st.get("infoHash").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    url = format!("magnet:?xt=urn:btih:{hash}");
                }
            }
        }
    }
    if url.is_empty() {
        return Err("Original .torrent or magnet link not available for seeding".to_string());
    }

    let target_hash = extract_btih_hash(&url, status_val.as_ref());

    // Guard against aria2 errorCode 12 ("InfoHash ... is already registered."):
    // if aria2 already has an active or waiting transfer for this infoHash, do
    // not submit a duplicate magnet/torrent.
    if let Some(ref hash) = target_hash {
        let mut existing_live_gid: Option<String> = None;
        if let Ok(active) = client.tell_active().await {
            for item in active {
                if item
                    .get("infoHash")
                    .and_then(|v| v.as_str())
                    .is_some_and(|ih| ih.eq_ignore_ascii_case(hash))
                {
                    existing_live_gid = item.get("gid").and_then(|v| v.as_str()).map(str::to_owned);
                    break;
                }
            }
        }
        if existing_live_gid.is_none() {
            if let Ok(waiting) = client.tell_waiting(0, 50).await {
                for item in waiting {
                    if item
                        .get("infoHash")
                        .and_then(|v| v.as_str())
                        .is_some_and(|ih| ih.eq_ignore_ascii_case(hash))
                    {
                        existing_live_gid = item.get("gid").and_then(|v| v.as_str()).map(str::to_owned);
                        break;
                    }
                }
            }
        }
        if let Some(live_gid) = existing_live_gid {
            if live_gid != gid {
                let _ = crate::db::remove_download_from_db(app.clone(), gid.clone());
                let _ = app.emit("download-removed", &gid);
            }
            return Ok("Seeding started".to_string());
        }
        // Also clear any stale stopped errorCode=12 [METADATA] entries for this hash.
        if let Ok(stopped) = client.tell_stopped(0, 50).await {
            for item in stopped {
                if item
                    .get("infoHash")
                    .and_then(|v| v.as_str())
                    .is_some_and(|ih| ih.eq_ignore_ascii_case(hash))
                {
                    if let Some(sgid) = item.get("gid").and_then(|v| v.as_str()) {
                        let _ = client.remove_download_result(sgid).await;
                    }
                }
            }
        }
    }

    let filename = record
        .as_ref()
        .and_then(|r| r.get("filename").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    let stored_path = record
        .as_ref()
        .and_then(|r| r.get("path").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();

    let dir = if let Some(d) = status_val
        .as_ref()
        .and_then(|v| v.get("dir"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        d.to_string()
    } else if !stored_path.is_empty() {
        let p = std::path::Path::new(&stored_path);
        if p.is_dir() {
            p.parent()
                .unwrap_or(p)
                .to_string_lossy()
                .to_string()
        } else {
            let parent = p.parent().unwrap_or(p);
            let grandparent = parent.parent();
            let default_dir = default_download_dir().ok();
            let is_multi_in_named_dir = !filename.is_empty()
                && parent
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n == filename);
            let is_multi_in_default_dir = grandparent.is_some_and(|gp| {
                default_dir
                    .as_deref()
                    .is_some_and(|dd| gp == std::path::Path::new(dd))
                    || target_hash.as_ref().is_some_and(|h| {
                        gp.join(format!("{h}.torrent")).is_file()
                            || gp.join(format!("{}.torrent", h.to_ascii_uppercase())).is_file()
                    })
            });
            if is_multi_in_named_dir || is_multi_in_default_dir {
                grandparent
                    .unwrap_or(parent)
                    .to_string_lossy()
                    .to_string()
            } else {
                parent.to_string_lossy().to_string()
            }
        }
    } else {
        default_download_dir()?
    };

    let _ = client.remove_download_result(&gid).await;

    let mut options = Map::new();
    options.insert("dir".to_string(), json!(dir));
    options.insert("bt-seed-unverified".to_string(), json!("true"));
    options.insert("auto-file-renaming".to_string(), json!("false"));
    options.insert("allow-overwrite".to_string(), json!("false"));
    options.insert("seed-time".to_string(), json!("1440"));

    let lower = url.to_lowercase();
    let local_path = std::path::Path::new(&url);
    // If aria2 saved `<dir>/<infoHash>.torrent` via `--bt-save-metadata=true`,
    // load it directly so seeding starts immediately without re-fetching [METADATA].
    let saved_torrent_path = target_hash.as_ref().and_then(|h| {
        let low = std::path::Path::new(&dir).join(format!("{h}.torrent"));
        if low.is_file() {
            return Some(low);
        }
        let up = std::path::Path::new(&dir).join(format!("{}.torrent", h.to_ascii_uppercase()));
        up.is_file().then_some(up)
    });

    let new_gid = if lower.starts_with("magnet:") {
        if let Some(ref tp) = saved_torrent_path {
            let bytes = std::fs::read(tp)
                .map_err(|e| format!("Failed to read saved torrent metadata: {e}"))?;
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            client.add_torrent(&b64, &[], options).await?
        } else {
            client.add_uri(&[url.clone()], options).await?
        }
    } else if local_path.is_file() {
        let bytes = std::fs::read(local_path)
            .map_err(|e| format!("Failed to read torrent file: {e}"))?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        client.add_torrent(&b64, &[], options).await?
    } else if lower.starts_with("http://") || lower.starts_with("https://") {
        let torrent_path = fetch_torrent_to_temp(&app, &url, None, None, None)
            .await?
            .ok_or_else(|| "URL did not return a .torrent file".to_string())?;
        let bytes = std::fs::read(&torrent_path)
            .map_err(|e| format!("Failed to read torrent file: {e}"))?;
        let _ = std::fs::remove_file(&torrent_path);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        client.add_torrent(&b64, &[], options).await?
    } else {
        return Err(format!("Torrent file not found: {url}"));
    };

    if new_gid != gid {
        // Preserve filename, full magnet/torrent URL, and size under the new GID
        // so the UI transitions cleanly from Completed -> Seeding without duplicating
        // or flashing a `[METADATA]` card.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let display_name = if filename.is_empty() {
            gid.clone()
        } else {
            filename.clone()
        };
        let size = record
            .as_ref()
            .and_then(|r| r.get("size").and_then(|v| v.as_str()))
            .unwrap_or("0 B")
            .to_string();
        let size_bytes = record
            .as_ref()
            .and_then(|r| r.get("size_bytes").and_then(|v| v.as_u64()));
        let added_at = record
            .as_ref()
            .and_then(|r| r.get("added_at").and_then(|v| v.as_i64()))
            .filter(|t| *t > 0)
            .unwrap_or(now_ms);
        let total_len_str = size_bytes.unwrap_or(0).to_string();
        let preserved = serde_json::json!({
            "gid": new_gid,
            "filename": display_name,
            "url": url,
            "path": stored_path,
            "dir": dir,
            "status": "seeding",
            "seeder": "true",
            "totalLength": total_len_str,
            "completedLength": total_len_str,
            "downloadSpeed": "0",
            "uploadSpeed": "0",
            "progress": 100,
            "size": size,
            "sizeBytes": size_bytes.unwrap_or(0),
            "addedAt": added_at,
            "isTorrent": true,
        });
        if lower.starts_with("magnet:") && saved_torrent_path.is_none() {
            if let Ok(mut map) = seeding_handoffs().lock() {
                map.insert(new_gid.clone(), preserved.clone());
            }
        }
        let _ = app.emit("download-progress", &preserved);
        let _ = app.emit(
            "download-live-log",
            &serde_json::json!({
                "gid": new_gid,
                "text": if saved_torrent_path.is_none() && lower.starts_with("magnet:") {
                    "Fetching metadata for seeding..."
                } else {
                    "Starting seeding..."
                }
            }),
        );
        let _ = crate::db::upsert_download(
            app.clone(),
            DownloadRecord {
                gid: new_gid,
                filename: display_name,
                url: url.clone(),
                size,
                status: "seeding".to_string(),
                progress: 100,
                added_at,
                path: if stored_path.is_empty() { None } else { Some(stored_path) },
                connections: Some(0),
                source: Some(if lower.starts_with("magnet:") { "magnet" } else { "torrent" }.to_string()),
                ytdlp_token: None,
                proxy: None,
                size_bytes,
            },
        );
        let _ = crate::db::remove_download_from_db(app.clone(), gid.clone());
        let _ = app.emit("download-removed", &gid);
    }
    Ok("Seeding started".to_string())
}

pub async fn remove_download(app: crate::ctx::AppHandle, gid: String) -> Result<String, String> {
    remove_download_with_delete(app, gid, None).await
}

pub async fn remove_download_with_delete(
    app: crate::ctx::AppHandle,
    gid: String,
    delete_files: Option<bool>,
) -> Result<String, String> {
    // Look up the download record for file path info (before removing it)
    let record = crate::db::get_download_by_gid(app.clone(), gid.clone())
        .ok()
        .flatten();
    let filename = record
        .as_ref()
        .and_then(|r| r.get("filename").and_then(|f| f.as_str()))
        .unwrap_or("")
        .to_string();
    let record_path = record
        .as_ref()
        .and_then(|r| r.get("path").and_then(|f| f.as_str()))
        .map(str::to_owned);

    if let Ok(mut handoffs) = seeding_handoffs().lock() {
        handoffs.remove(&gid);
    }

    let client = Aria2Client::new()?;
    // Mark cancelled FIRST so the polling loop never shows "complete" for this GID
    crate::extension::mark_cancelled(&gid);
    if let Ok(mut cancelled) = app.state().cancelled_reqwest_downloads.lock() {
        cancelled.insert(gid.clone());
    }
    if let Ok(mut paused) = app.state().paused_reqwest_downloads.lock() {
        paused.remove(&gid);
    }
    println!("[>] Attempting to remove active download: {}", gid);

    let mut removed_ok = false;

    match client.remove(&gid).await {
        Ok(result) if !result.is_null() => {
            println!("[âœ“] Successfully removed active download: {}", gid);
            removed_ok = true;
        }
        _ => {}
    }

    if !removed_ok {
        println!("[>] Attempting to remove from stopped downloads: {}", gid);
        match client.remove_download_result(&gid).await {
            Ok(result) if !result.is_null() => {
                println!("[âœ“] Successfully removed stopped download: {}", gid);
                removed_ok = true;
            }
            Ok(_) => {
                // History-only row: aria2 no longer knows this GID.
                println!(
                    "[âœ“] Aria2 has no record for {}; removing local DB entry.",
                    gid
                );
                removed_ok = true;
            }
            Err(e) => {
                let lower = e.to_lowercase();
                if lower.contains("not found") || e.contains("Invalid GID") {
                    println!(
                        "[âœ“] Aria2 reports missing/invalid GID for {}: {}. Removing local DB entry.",
                        gid, e
                    );
                    removed_ok = true;
                } else {
                    return Err(format!("[âœ—] Failed to remove download {}: {}", gid, e));
                }
            }
        }
    }

    // Delete file from disk if requested or enabled in settings (best-effort, never fail the command)
    if removed_ok && (!filename.is_empty() || record_path.is_some()) {
        if let Err(e) = delete_file_if_enabled(&filename, record_path.as_deref(), delete_files) {
            println!("[!] File deletion failed (non-fatal): {}", e);
        }
    }

    if removed_ok {
        // `remove`/`removeDownloadResult` only touch aria2's in-memory queue.
        // Delete the persisted row so the card cannot return after a restart.
        crate::db::remove_download_from_db(app.clone(), gid.clone())?;
        Ok(gid)
    } else {
        Err(format!("[âœ—] Failed to remove download {}", gid))
    }
}

/// If `delete_files` is `Some(true)` (or `None` and `delete_file_on_cancel` is enabled),
/// delete the file or multi-file torrent directory from disk inside the configured download dir.
/// Also deletes the aria2 control file (`.aria2` sidecar) if present.
fn delete_file_if_enabled(
    filename: &str,
    record_path: Option<&str>,
    delete_files: Option<bool>,
) -> Result<(), String> {
    if delete_files == Some(false) {
        return Ok(());
    }
    // Read setting directly from DB to avoid stale AppState
    let settings = crate::db::load_settings_from_db()?;
    if !delete_files.unwrap_or(settings.delete_file_on_cancel) {
        return Ok(());
    }
    let dir = &settings.download_location;

    // Resolve canonical download directory first
    let canonical_dir = match std::fs::canonicalize(dir) {
        Ok(p) => p,
        Err(_) => {
            // If the configured download dir cannot be resolved, refuse to delete to be safe
            return Err(format!("Configured download directory does not exist: {}", dir));
        }
    };

    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if !filename.is_empty() {
        candidates.push(std::path::Path::new(dir).join(filename));
    }
    if let Some(rp) = record_path.filter(|s| !s.is_empty()) {
        let p = std::path::Path::new(rp);
        if p.exists() {
            candidates.push(p.to_path_buf());
        }
    }

    for target_path in candidates {
        if !target_path.exists() {
            continue;
        }
        let Ok(canonical_target) = std::fs::canonicalize(&target_path) else {
            continue;
        };
        if !canonical_target.starts_with(&canonical_dir) || canonical_target == canonical_dir {
            println!("[!] Refusing to delete path outside download dir: {}", canonical_target.display());
            continue;
        }
        if canonical_target.is_dir() {
            println!("[remove] Deleting directory: {}", canonical_target.display());
            std::fs::remove_dir_all(&canonical_target)
                .map_err(|e| format!("Failed to delete directory {}: {}", canonical_target.display(), e))?;
        } else {
            println!("[remove] Deleting file: {}", canonical_target.display());
            std::fs::remove_file(&canonical_target)
                .map_err(|e| format!("Failed to delete file {}: {}", canonical_target.display(), e))?;
        }
        let control_file = format!("{}.aria2", canonical_target.display());
        let control_path = std::path::Path::new(&control_file);
        if control_path.exists() {
            let _ = std::fs::remove_file(control_path);
        }
        break;
    }

    Ok(())
}

pub async fn retry_download(app: crate::ctx::AppHandle, gid: String) -> Result<String, String> {
    println!("[~] Retrying download for GID: {}", gid);

    let record = crate::db::get_download_by_gid(app.clone(), gid.clone())
        .ok()
        .flatten();

    let mut url = record
        .as_ref()
        .and_then(|r| r.get("url").and_then(|u| u.as_str()))
        .unwrap_or("")
        .to_string();

    let filename_opt: Option<String> = record
        .as_ref()
        .and_then(|r| r.get("filename").and_then(|f| f.as_str()))
        .map(|s| s.to_string());

    let connections_opt: Option<u32> = record
        .as_ref()
        .and_then(|r| {
            r.get("connections")
                .and_then(|s| s.as_i64())
                .or_else(|| r.get("connections").and_then(|s| s.as_u64().map(|v| v as i64)))
        })
        .map(|s| s.max(1) as u32);

    let source = record
        .as_ref()
        .and_then(|r| r.get("source").and_then(|s| s.as_str()))
        .unwrap_or("")
        .to_string();

    let dir_opt: Option<String> = record.as_ref().and_then(|r| {
        r.get("path")
            .and_then(|p| p.as_str())
            .and_then(|p| {
                std::path::Path::new(p)
                    .parent()
                    .map(|parent| parent.to_string_lossy().to_string())
            })
    });

    if url.is_empty() {
        if let Ok(details) = get_download_details(gid.clone()).await {
            if let Some(files) = details.get("files").and_then(|f| f.as_array()) {
                if let Some(first) = files.first() {
                    if let Some(uris) = first.get("uris").and_then(|u| u.as_array()) {
                        if let Some(first_uri) = uris.first() {
                            if let Some(uri) = first_uri.get("uri").and_then(|v| v.as_str()) {
                                url = uri.to_string();
                            }
                        }
                    }
                }
            }
        }
    }

    if url.is_empty() {
        return Err("Could not determine original URL for retry".to_string());
    }

    // Decide whether we can safely resume the partial file on disk.
    // Resume is safe only when the server still serves the same content
    // (same Content-Length, supports Range). Temporary CDN URLs often
    // expire â€” resuming with a stale URL causes silent corruption.
    let mut can_resume = false;
    if let (Some(ref fname), Some(ref dir)) = (&filename_opt, &dir_opt) {
        let partial = std::path::PathBuf::from(dir).join(fname);
        if partial.exists() {
            if let Ok(local_size) = std::fs::metadata(&partial).map(|m| m.len()) {
                if local_size > 0 {
                    // HEAD request: check Range support + Content-Length
                    can_resume = match async {
                        let client = crate::util::configured_client_builder(&app)?
                            .timeout(std::time::Duration::from_secs(15))
                            .build()?;
                        let resp = client.head(&url).send().await?;
                        Ok::<_, Box<dyn std::error::Error>>(resp)
                    }.await {
                        Ok(resp) => {
                            let ranges = resp.headers().get("accept-ranges")
                                .and_then(|v| v.to_str().ok())
                                .map(|v| v.contains("bytes"))
                                .unwrap_or(false);
                            let server_len = resp.content_length();
                            let status_ok = resp.status().is_success();
                            let matches = server_len.map(|cl| cl > local_size).unwrap_or(false);
                            let ok = status_ok && ranges && matches;
                            println!("[~] Resume check: status={} ranges={} server_len={:?} local={} â†’ {}",
                                resp.status(), ranges, server_len, local_size, if ok { "RESUME" } else { "FRESH" });
                            ok
                        }
                        Err(e) => {
                            println!("[~] Resume check failed ({}), will start fresh", e);
                            false
                        }
                    };
                }
            }
        }
    }

    // Always remove the .aria2 control file â€” it may reference stale URIs.
    // If resuming, we keep the partial data file and pass continue=true to aria2.
    // If fresh start, we remove everything.
    if let (Some(ref fname), Some(ref dir)) = (&filename_opt, &dir_opt) {
        if !fname.is_empty() {
            let control = std::path::PathBuf::from(dir).join(format!("{}.aria2", fname));
            if control.exists() {
                if let Err(e) = std::fs::remove_file(&control) {
                    println!("[!] Failed to remove control file {}: {}", control.display(), e);
                } else {
                    println!("[~] Removed .aria2 control file: {}", control.display());
                }
            }
            if !can_resume {
                let partial = std::path::PathBuf::from(dir).join(fname);
                if partial.exists() {
                    if let Err(e) = std::fs::remove_file(&partial) {
                        println!("[!] Failed to remove partial file {}: {}", partial.display(), e);
                    } else {
                        println!("[~] Removed partial file for fresh start: {}", partial.display());
                    }
                }
            }
        }
    }

    let _ = remove_download(app.clone(), gid.clone()).await;
    let _ = crate::db::remove_download_from_db(app.clone(), gid.clone());

    println!("[~] Re-adding for retry. source={}, url={}", source, url);

    if source == "yt-dlp" {
        crate::ytdlp::add_yt_download(app, url, "best".to_string(), None, dir_opt, None, None, None, None).await
    } else {
        add_download(app, url, filename_opt, connections_opt, dir_opt, None, None, None, Some(can_resume)).await
    }
}

pub async fn get_pending_downloads(app: crate::ctx::AppHandle) -> Result<Vec<PendingDownload>, String> {
    let state = app.state();
    let downloads = lock(&state.pending_downloads)?.clone();
    Ok(downloads)
}

pub async fn remove_pending_download(index: usize, app: crate::ctx::AppHandle) -> Result<(), String> {
    let state = app.state();
    let mut downloads = lock(&state.pending_downloads)?;
    if index < downloads.len() {
        downloads.remove(index);
        Ok(())
    } else {
        Err("Invalid index".to_string())
    }
}

// Re-export set_current_rpc_port usage for settings commands that live in db
#[allow(dead_code)]
pub fn touch_rpc_port(port: u32) {
    set_current_rpc_port(port);
}

/// Check if proxy is configured from the app settings (not via aria2 RPC â€” too flaky).
pub async fn check_aria2_proxy(
    app: crate::ctx::AppHandle,
) -> Result<serde_json::Value, String> {
    let state = app.state();
    let settings = lock(&state.proxy_settings)?;
    let configured = settings.proxy_type != "none" && !settings.proxy_host.is_empty();
    let proxy = if configured {
        let scheme = if settings.proxy_type == "socks5" { "socks5" } else { "http" };
        format!("{}://{}:{}", scheme, settings.proxy_host, settings.proxy_port)
    } else {
        String::new()
    };
    let has_auth = !settings.proxy_user.is_empty();
    println!("[check-aria2-proxy] configured={}, proxy={}, hasAuth={}", configured, proxy, has_auth);
    Ok(serde_json::json!({
        "configured": configured,
        "proxy": proxy,
        "hasAuth": has_auth,
    }))
}

/// Test proxy connection by making a request through the configured proxy.
pub async fn test_proxy(
    proxy_type: String,
    proxy_host: String,
    proxy_port: u32,
    proxy_user: Option<String>,
    proxy_pass: Option<String>,
) -> Result<serde_json::Value, String> {
    let start = std::time::Instant::now();

    let proxy_url = if proxy_type == "socks5" {
        format!("socks5://{}:{}", proxy_host, proxy_port)
    } else {
        format!("http://{}:{}", proxy_host, proxy_port)
    };

    println!("[proxy-test] Testing proxy: {}", proxy_url);

    let proxy = reqwest::Proxy::all(&proxy_url).map_err(|e| format!("Invalid proxy URL: {}", e))?;

    let proxy = if let (Some(user), Some(pass)) = (&proxy_user, &proxy_pass) {
        if !user.is_empty() {
            proxy.basic_auth(user, pass)
        } else {
            proxy
        }
    } else {
        proxy
    };

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36")
        .proxy(proxy)
        .build()
        .map_err(|e| format!("Failed to build client: {}", e))?;

    match client.get("https://httpbin.org/ip").send().await {
        Ok(resp) => {
            let elapsed = start.elapsed().as_millis() as u64;
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            println!("[proxy-test] Proxy OK: {} ({}ms) â€” {}", status, elapsed, body.trim());
            Ok(serde_json::json!({
                "ok": status >= 200 && status < 400,
                "status": status,
                "latencyMs": elapsed,
                "message": format!("Connected through proxy ({}ms)", elapsed),
                "ip": serde_json::from_str::<serde_json::Value>(&body)
                    .ok().and_then(|v| v.get("origin").cloned())
                    .unwrap_or(serde_json::Value::Null),
            }))
        }
        Err(e) => {
            let elapsed = start.elapsed().as_millis() as u64;
            println!("[proxy-test] Proxy FAILED ({}ms): {}", elapsed, e);
            Ok(serde_json::json!({
                "ok": false,
                "status": 0,
                "latencyMs": elapsed,
                "message": format!("Connection failed: {}", e),
            }))
        }
    }
}

/// Test whether the configured proxy can reach a specific download URL.
pub async fn test_proxy_url(
    app: crate::ctx::AppHandle,
    url: String,
    headers: Option<std::collections::HashMap<String, String>>,
) -> Result<serde_json::Value, String> {
    let start = std::time::Instant::now();
    let state = app.state();
    let settings = lock(&state.proxy_settings)?.clone();

    let proxy_url = if settings.proxy_type != "none" && !settings.proxy_host.is_empty() {
        let scheme = if settings.proxy_type == "socks5" { "socks5" } else { "http" };
        format!("{}://{}:{}", scheme, settings.proxy_host, settings.proxy_port)
    } else {
        String::new()
    };

    if proxy_url.is_empty() {
        return Ok(serde_json::json!({
            "ok": false,
            "status": 0,
            "latencyMs": 0,
            "direct": true,
            "message": "Proxy is disabled",
        }));
    }

    println!("[proxy-url-test] Testing {} through {}", url, proxy_url);

    let mut proxy = reqwest::Proxy::all(&proxy_url)
        .map_err(|e| format!("Invalid proxy URL: {}", e))?;
    if !settings.proxy_user.is_empty() {
        proxy = proxy.basic_auth(&settings.proxy_user, &settings.proxy_pass);
    }

    let mut builder = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36")
        .danger_accept_invalid_certs(!settings.verify_ssl)
        .proxy(proxy);

    if let Some(hdrs) = headers {
        let mut hdr_map = reqwest::header::HeaderMap::new();
        for (k, v) in &hdrs {
            if let (Ok(name), Ok(val)) = (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                if name == reqwest::header::USER_AGENT {
                    continue;
                }
                hdr_map.insert(name, val);
            }
        }
        builder = builder.default_headers(hdr_map);
    }

    let client = builder
        .build()
        .map_err(|e| format!("Failed to build client: {}", e))?;

    let (resp, method) = match client.head(&url).send().await {
        Ok(resp) if !matches!(resp.status().as_u16(), 403 | 405 | 501) => (resp, "HEAD"),
        Ok(_) | Err(_) => {
            match client
                .get(&url)
                .header(reqwest::header::RANGE, "bytes=0-0")
                .send()
                .await
            {
                Ok(resp) => (resp, "GET (range)"),
                Err(e) => {
                    let elapsed = start.elapsed().as_millis() as u64;
                    println!("[proxy-url-test] {} FAILED ({}ms): {}", url, elapsed, e);
                    return Ok(serde_json::json!({
                        "ok": false,
                        "status": 0,
                        "latencyMs": elapsed,
                        "method": "GET (range)",
                        "error": e.to_string(),
                    }));
                }
            }
        }
    };

    let elapsed = start.elapsed().as_millis() as u64;
    let status = resp.status().as_u16();
    let status_text = resp.status().canonical_reason().unwrap_or("").to_string();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let content_length = resp.content_length().unwrap_or(0);
    let ok = status >= 200 && status < 400;
    let message = if ok {
        format!("URL reachable through proxy ({} in {}ms)", status, elapsed)
    } else {
        format!("URL not reachable through proxy (HTTP {} {})", status, status_text)
    };

    println!("[proxy-url-test] {} â†’ {} ({}ms, {})", url, status, elapsed, message);

    Ok(serde_json::json!({
        "ok": ok,
        "status": status,
        "statusText": status_text,
        "latencyMs": elapsed,
        "contentLength": content_length,
        "contentType": content_type,
        "method": method,
        "message": message,
    }))
}

/// Detect system HTTP proxy settings.
/// Returns { enabled, host, port } â€” works on Windows, macOS, and Linux.
pub async fn detect_system_proxy() -> Result<serde_json::Value, String> {
    let result = detect_proxy_inner()?;
    println!("[detect-proxy] enabled={}, host='{}', port={}", result.0, result.1, result.2);
    Ok(serde_json::json!({
        "enabled": result.0,
        "host": result.1,
        "port": result.2,
        "message": if result.0 { format!("Detected: {}:{}", result.1, result.2) } else { "No system proxy detected".into() }
    }))
}

/// (enabled, host, port)
fn detect_proxy_inner() -> Result<(bool, String, u32), String> {
    #[cfg(target_os = "windows")]
    { return detect_proxy_windows(); }

    #[cfg(target_os = "macos")]
    { return detect_proxy_macos(); }

    #[cfg(target_os = "linux")]
    { return detect_proxy_linux(); }

    #[allow(unreachable_code)]
    Ok((false, String::new(), 0))
}

#[cfg(target_os = "windows")]
fn detect_proxy_windows() -> Result<(bool, String, u32), String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let settings = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings")
        .map_err(|e| format!("Failed to open registry: {}", e))?;

    let enabled: u32 = settings.get_value("ProxyEnable").unwrap_or(0);
    if enabled == 0 { return Ok((false, String::new(), 0)); }

    let server: String = settings.get_value("ProxyServer").unwrap_or_default();
    if server.is_empty() { return Ok((false, String::new(), 0)); }

    parse_proxy_string(&server)
}

#[cfg(target_os = "macos")]
fn detect_proxy_macos() -> Result<(bool, String, u32), String> {
    use std::process::Command;

    let output = Command::new("scutil").arg("--proxy").output()
        .map_err(|e| format!("Failed to run scutil: {}", e))?;
    let stdout = String::from_utf8_lossy(&output.stdout);

    let mut proxy_enabled = false;
    let mut proxy_host = String::new();
    let mut proxy_port: u32 = 0;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed == "HTTPEnable : 1" || trimmed == "HTTPSEnable : 1" {
            proxy_enabled = true;
        }
        if let Some(v) = trimmed.strip_prefix("HTTPProxy : ") {
            if !v.is_empty() { proxy_host = v.to_string(); }
        }
        if let Some(v) = trimmed.strip_prefix("HTTPPort : ") {
            proxy_port = v.parse().unwrap_or(0);
        }
    }

    Ok((proxy_enabled && !proxy_host.is_empty() && proxy_port > 0, proxy_host, proxy_port))
}

#[cfg(target_os = "linux")]
fn detect_proxy_linux() -> Result<(bool, String, u32), String> {
    // Check environment variables (standard for GNOME/KDE/Wayland proxy settings)
    for var in &["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"] {
        if let Ok(val) = std::env::var(var) {
            if !val.is_empty() {
                if let Some((h, p)) = parse_proxy_url(&val) {
                    return Ok((true, h, p));
                }
            }
        }
    }
    Ok((false, String::new(), 0))
}

/// Parse "host:port" or "http=host:port;https=host:port" format (Windows).
fn parse_proxy_string(server: &str) -> Result<(bool, String, u32), String> {
    // Try "http=host:port" first
    if let Some(http_part) = server.split(';').find(|s| s.starts_with("http=")) {
        let addr = http_part.trim_start_matches("http=");
        if let Some((h, p)) = addr.rsplit_once(':') {
            return Ok((true, h.to_string(), p.parse().unwrap_or(0)));
        }
    }
    // Fallback: "host:port"
    if let Some((h, p)) = server.rsplit_once(':') {
        return Ok((true, h.to_string(), p.parse().unwrap_or(0)));
    }
    Ok((false, String::new(), 0))
}

/// Parse "http://host:port" or "socks5://host:port" URL format.
#[allow(dead_code)]
fn parse_proxy_url(url: &str) -> Option<(String, u32)> {
    let stripped = url.trim();
    // Remove scheme: http://host:port or socks5://host:port
    let addr = if let Some(pos) = stripped.find("://") {
        &stripped[pos + 3..]
    } else { stripped };
    if let Some((h, p)) = addr.rsplit_once(':') {
        let port: u32 = p.parse().ok()?;
        if !h.is_empty() && port > 0 { return Some((h.to_string(), port)); }
    }
    None
}

pub async fn reqwest_download(
    app: crate::ctx::AppHandle,
    gid: Option<String>,
    url: String,
    filename: String,
    dir: Option<String>,
    headers: Option<std::collections::HashMap<String, String>>,
    resume: bool,
) -> Result<String, String> {
    let download_dir = if let Some(d) = dir.filter(|s| !s.trim().is_empty()) {
        d
    } else {
        let state = app.state();
        let settings = lock(&state.proxy_settings)?;
        settings.download_location.clone()
    };

    let file_path = std::path::PathBuf::from(&download_dir).join(&filename);
    // Remove stale .aria2 control file so future retries don't resume from
    // corrupted partial data left by a previous aria2 attempt.
    let control_file = file_path.with_file_name(format!("{}.aria2", file_path.file_name().unwrap_or_default().to_string_lossy()));
    if control_file.exists() {
        let _ = std::fs::remove_file(&control_file);
    }
    println!("[reqwest] Downloading {} â†’ {}", url, file_path.display());

    // Same client the rest of the app uses: the Settings-page proxy applies
    // here too, otherwise the aria2 fallback silently goes direct.
    let mut builder = crate::util::configured_client_builder(&app)?
        .timeout(std::time::Duration::from_secs(300))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36");

    if let Some(hdrs) = headers {
        let mut hdr_map = reqwest::header::HeaderMap::new();
        for (k, v) in &hdrs {
            if let (Ok(name), Ok(val)) = (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                // Skip user-agent â€” already set above
                if name == reqwest::header::USER_AGENT { continue; }
                hdr_map.insert(name, val);
            }
        }
        builder = builder.default_headers(hdr_map);
    }

    // Register as an active reqwest retry immediately and clear the failed
    // aria2 stopped entry so the poller stops emitting the stale error row.
    struct ReqwestGuard {
        app: crate::ctx::AppHandle,
        gid: Option<String>,
    }
    impl Drop for ReqwestGuard {
        fn drop(&mut self) {
            if let Some(ref g) = self.gid {
                if let Ok(mut set) = self.app.state().active_reqwest_downloads.lock() {
                    set.remove(g);
                }
            }
        }
    }
    if let Some(ref orig_gid) = gid {
        if let Ok(mut set) = app.state().active_reqwest_downloads.lock() {
            set.insert(orig_gid.clone());
        }
        if let Ok(client) = Aria2Client::new() {
            let _ = client.remove_download_result(orig_gid).await;
        }
    }
    let _guard = ReqwestGuard { app: app.clone(), gid: gid.clone() };

    let emit_log = |msg: &str| {
        if let Some(ref orig_gid) = gid {
            let _ = app.emit(
                "download-live-log",
                &serde_json::json!({ "gid": orig_gid, "text": msg }),
            );
        }
    };
    let path_str = file_path.to_string_lossy().to_string();
    let emit_progress = |st: &str, completed: u64, total_len: u64, speed_bps: u64, err_msg: Option<&str>| {
        if let Some(ref orig_gid) = gid {
            let mut payload = serde_json::json!({
                "gid": orig_gid,
                "status": st,
                "filename": filename,
                "path": path_str,
                "url": url,
                "completedLength": completed.to_string(),
                "totalLength": total_len.to_string(),
                "downloadSpeed": speed_bps.to_string(),
                "connections": "1",
            });
            if let Some(msg) = err_msg {
                payload["errorMessage"] = serde_json::json!(msg);
            }
            let _ = app.emit("download-progress", &payload);
        }
    };
    let host = url
        .split("://")
        .nth(1)
        .and_then(|s| s.split('/').next())
        .and_then(|s| s.split(':').next())
        .unwrap_or("server");
    emit_log(&format!("Connecting to {} via HTTP...", host));
    emit_progress("active", 0, 0, 0, None);

    let client = builder.build().map_err(|e| {
        let msg = format!("Failed to build HTTP client: {}", e);
        emit_log("");
        emit_progress("error", 0, 0, 0, Some(&msg));
        msg
    })?;

    let existing_len = if resume {
        std::fs::metadata(&file_path).map(|m| m.len()).unwrap_or(0)
    } else {
        0
    };
    let mut req = client.get(&url);
    if existing_len > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={}-", existing_len));
    }
    let response = req.send().await.map_err(|e| {
        let msg = format!("Request failed: {}", e);
        emit_log("");
        emit_progress("error", 0, 0, 0, Some(&msg));
        msg
    })?;
    let status = response.status();
    if !status.is_success() {
        let msg = format!("HTTP {} {}", status.as_u16(), status.canonical_reason().unwrap_or(""));
        emit_log("");
        emit_progress("error", 0, 0, 0, Some(&msg));
        return Err(msg);
    }

    let resuming = status == reqwest::StatusCode::PARTIAL_CONTENT && existing_len > 0;
    let resp_len = response.content_length().unwrap_or(0);
    let total = if resuming && resp_len > 0 {
        existing_len + resp_len
    } else {
        resp_len
    };
    let mut downloaded: u64 = if resuming { existing_len } else { 0 };
    println!("[reqwest] Response: {} — {} bytes (resuming={})", status, total, resuming);
    emit_progress("active", downloaded, total, 0, None);
    if total > 0 {
        emit_log(&format!("Downloading via HTTP ({})...", crate::util::format_bytes(total)));
    } else {
        emit_log("Downloading via HTTP...");
    }

    let mut file = if resuming {
        std::fs::OpenOptions::new()
            .append(true)
            .open(&file_path)
            .map_err(|e| {
                let msg = format!("Failed to open partial file: {}", e);
                emit_log("");
                emit_progress("error", downloaded, total, 0, Some(&msg));
                msg
            })?
    } else {
        std::fs::File::create(&file_path).map_err(|e| {
            let msg = format!("Failed to create file: {}", e);
            emit_log("");
            emit_progress("error", 0, total, 0, Some(&msg));
            msg
        })?
    };
    let mut stream = response.bytes_stream();
    use futures_util::StreamExt;
    let mut last_emit = std::time::Instant::now();
    let mut last_bytes: u64 = downloaded;
    let mut rate_window_start = std::time::Instant::now();
    let mut rate_window_bytes: u64 = 0;
    while let Some(chunk) = stream.next().await {
        if let Some(ref orig_gid) = gid {
            let is_cancelled = app
                .state()
                .cancelled_reqwest_downloads
                .lock()
                .map(|mut s| s.remove(orig_gid))
                .unwrap_or(false);
            if is_cancelled {
                drop(file);
                let _ = delete_file_if_enabled(&filename, None, None);
                emit_log("");
                return Ok("cancelled".to_string());
            }
            let is_paused = app
                .state()
                .paused_reqwest_downloads
                .lock()
                .map(|s| s.contains(orig_gid))
                .unwrap_or(false);
            if is_paused {
                drop(file);
                let progress = if total > 0 {
                    ((downloaded as f64 / total as f64) * 100.0).round() as i32
                } else {
                    0
                };
                let size_str = if total > 0 {
                    format!(
                        "{} / {}",
                        crate::util::format_bytes(downloaded),
                        crate::util::format_bytes(total)
                    )
                } else {
                    crate::util::format_bytes(downloaded)
                };
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64;
                let _ = crate::db::upsert_download(
                    app.clone(),
                    crate::state::DownloadRecord {
                        gid: orig_gid.clone(),
                        filename: filename.clone(),
                        url: url.clone(),
                        size: size_str,
                        status: "paused".to_string(),
                        progress,
                        added_at: now_ms,
                        path: Some(path_str.clone()),
                        connections: Some(1),
                        source: Some("reqwest".to_string()),
                        ytdlp_token: None,
                        proxy: None,
                        size_bytes: if total > 0 { Some(total) } else { None },
                    },
                );
                emit_log("");
                emit_progress("paused", downloaded, total, 0, None);
                return Ok("paused".to_string());
            }
        }
        let chunk = chunk.map_err(|e| {
            let msg = format!("Download stream error: {}", e);
            emit_log("");
            emit_progress("error", downloaded, total, 0, Some(&msg));
            msg
        })?;
        std::io::Write::write_all(&mut file, &chunk).map_err(|e| {
            let msg = format!("Write error: {}", e);
            emit_log("");
            emit_progress("error", downloaded, total, 0, Some(&msg));
            msg
        })?;
        downloaded += chunk.len() as u64;
        // Enforce live global download speed limit for HTTP fallback transfers.
        let limit_bps = app
            .state()
            .proxy_settings
            .lock()
            .map(|s| s.global_max_download_speed() as u64 * 1024)
            .unwrap_or(0);
        if limit_bps > 0 {
            rate_window_bytes += chunk.len() as u64;
            let expected = std::time::Duration::from_secs_f64(rate_window_bytes as f64 / limit_bps as f64);
            let win_elapsed = rate_window_start.elapsed();
            if expected > win_elapsed {
                tokio::time::sleep(expected - win_elapsed).await;
            }
            if rate_window_start.elapsed() >= std::time::Duration::from_secs(1) {
                rate_window_start = std::time::Instant::now();
                rate_window_bytes = 0;
            }
        } else {
            rate_window_start = std::time::Instant::now();
            rate_window_bytes = 0;
        }
        let elapsed = last_emit.elapsed();
        if elapsed >= std::time::Duration::from_millis(350) {
            let secs = elapsed.as_secs_f64().max(0.05);
            let speed = ((downloaded.saturating_sub(last_bytes)) as f64 / secs) as u64;
            last_emit = std::time::Instant::now();
            last_bytes = downloaded;
            emit_progress("active", downloaded, total, speed, None);
            if total > 0 {
                let pct = ((downloaded as f64 / total as f64) * 100.0).min(100.0) as u32;
                emit_log(&format!("Downloading via HTTP ({pct}%)..."));
            } else {
                emit_log(&format!("Downloading via HTTP ({})...", crate::util::format_bytes(downloaded)));
            }
        }
    }
    emit_log("");

    println!("[reqwest] Downloaded {} bytes -> {}", downloaded, file_path.display());

    // Persist to DB as completed, reusing the failed aria2 gid when available
    // so the row updates in-place instead of creating a duplicate card.
    let effective_gid = gid.clone().unwrap_or_else(|| format!("reqwest-{}", uuid::Uuid::new_v4()));
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let record = crate::state::DownloadRecord {
        gid: effective_gid.clone(),
        filename: filename.clone(),
        url: url.clone(),
        size: crate::util::format_bytes(downloaded),
        status: "complete".to_string(),
        progress: 100,
        added_at: now_ms,
        path: Some(path_str.clone()),
        connections: None,
        source: Some("reqwest".to_string()),
        ytdlp_token: None,
        proxy: None,
        size_bytes: Some(downloaded),
    };
    let _ = crate::db::upsert_download(app.clone(), record);
    // If this reqwest download replaced a failed aria2 gid, evict the stale
    // error entry from aria2's stopped queue so the next poll doesn't shadow
    // our completed DB record.
    if let Ok(client) = Aria2Client::new() {
        let _ = client.remove_download_result(&effective_gid).await;
    }
    if let Ok(mut set) = app.state().active_reqwest_downloads.lock() {
        set.remove(&effective_gid);
        if let Some(ref g) = gid {
            set.remove(g);
        }
    }
    emit_progress("complete", downloaded, downloaded, 0, None);

    Ok(downloaded.to_string())
}

pub async fn get_download_events(gid: String) -> Result<Vec<serde_json::Value>, String> {
    crate::db::get_download_events(&gid)
}

#[cfg(test)]
mod header_list_tests {
    use super::build_header_list;
    use std::collections::HashMap;

    #[test]
    fn skips_protocol_and_adds_default_ua() {
        let mut h: HashMap<String, String> = HashMap::new();
        h.insert("Cookie".into(), "a=1".into());
        h.insert("protocol".into(), "https".into());
        let list = build_header_list(&h);
        assert!(list.contains(&"Cookie: a=1".to_string()), "cookie kept: {list:?}");
        assert!(!list.iter().any(|l| l.starts_with("protocol:")), "protocol dropped");
        assert_eq!(list.iter().filter(|l| l.starts_with("User-Agent:")).count(), 1);
    }

    #[test]
    fn keeps_a_caller_supplied_ua() {
        let mut h: HashMap<String, String> = HashMap::new();
        h.insert("User-Agent".into(), "X/1".into());
        assert_eq!(build_header_list(&h), vec!["User-Agent: X/1".to_string()]);
    }
}

#[cfg(test)]
mod torrent_detection_tests {
    use super::{extract_cd_torrent_filename, is_torrent_url_or_name, should_probe_for_torrent};

    #[test]
    fn detects_torrent_by_url_or_filename() {
        assert!(is_torrent_url_or_name("https://example.com/ubuntu.torrent", None));
        assert!(is_torrent_url_or_name("https://example.com/ubuntu.TORRENT?dl=1#top", None));
        assert!(is_torrent_url_or_name(
            "https://archlinux.org/releng/releases/2026.12.01/torrent/",
            Some("archlinux-2026.12.01-x86_64.iso.torrent"),
        ));
        assert!(!is_torrent_url_or_name(
            "https://archlinux.org/releng/releases/2026.12.01/archlinux-2026.12.01-x86_64.iso",
            Some("archlinux-2026.12.01-x86_64.iso"),
        ));
    }

    #[test]
    fn probes_archlinux_style_torrent_urls_only() {
        assert!(should_probe_for_torrent(
            "https://archlinux.org/releng/releases/2026.12.01/torrent/",
            None,
        ));
        assert!(!should_probe_for_torrent(
            "https://example.com/archive.zip",
            Some("archive.zip"),
        ));
    }

    #[test]
    fn extracts_content_disposition_torrent_filenames() {
        assert_eq!(
            extract_cd_torrent_filename("attachment; filename=archlinux-2026.12.01-x86_64.iso.torrent").as_deref(),
            Some("archlinux-2026.12.01-x86_64.iso.torrent"),
        );
        assert_eq!(
            extract_cd_torrent_filename("attachment; filename=\"ubuntu-24.04.torrent\"").as_deref(),
            Some("ubuntu-24.04.torrent"),
        );
        assert_eq!(
            extract_cd_torrent_filename("attachment; filename*=UTF-8''my%20file.torrent").as_deref(),
            Some("my file.torrent"),
        );
    }
}
