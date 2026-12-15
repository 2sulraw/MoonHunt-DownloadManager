//! aria2c process lifecycle: resolve binary, kill, spawn with settings.

use crate::state::{set_current_rpc_port, ProxySettings, ARIA2_RPC_TOKEN};
use crate::util::cmd_no_window;
use std::fs;

/// Kill existing aria2c processes so a fresh instance can bind the RPC port.
pub fn kill_aria2c() {
    #[cfg(target_os = "windows")]
    {
        for image in ["aria2-moonhunt.exe", "aria2c.exe"] {
            let _ = cmd_no_window("taskkill")
                .args(["/IM", image, "/F"])
                .output();
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        for pattern in ["aria2-moonhunt", "aria2c"] {
            let _ = std::process::Command::new("pkill")
                .args(["-f", pattern])
                .output();
        }
    }
}

pub(crate) fn resolve_aria2c_bin() -> Result<std::path::PathBuf, String> {
    // Tauri bundles the sidecar under the target-triple name; dev builds use a
    // plain binary. Try both next to the app exe, then the dev binaries dir.
    let exe_dir = std::env::current_exe()
        .map_err(|e| format!("Cannot find current exe: {}", e))?
        .parent()
        .ok_or("Cannot get exe parent dir")?
        .to_path_buf();
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    // Platform-specific candidates: bundled sidecar name, plain name, dev dir
    #[cfg(target_os = "windows")]
    let candidates = [
        exe_dir.join("aria2-moonhunt-x86_64-pc-windows-msvc.exe"),
        exe_dir.join("aria2-moonhunt.exe"),
        manifest_dir.join("binaries").join("aria2-moonhunt.exe"),
    ];
    #[cfg(target_os = "macos")]
    let candidates = [
        exe_dir.join("aria2-moonhunt-x86_64-apple-darwin"),
        exe_dir.join("aria2-moonhunt"),
        manifest_dir.join("binaries").join("aria2-moonhunt"),
        exe_dir.join("aria2c-x86_64-apple-darwin"),
        exe_dir.join("aria2c"),
        manifest_dir.join("binaries").join("aria2c"),
    ];
    #[cfg(target_os = "linux")]
    let candidates = [
        exe_dir.join("aria2-moonhunt-x86_64-unknown-linux-gnu"),
        exe_dir.join("aria2-moonhunt"),
        manifest_dir.join("binaries").join("aria2-moonhunt-x86_64-unknown-linux-gnu"),
        manifest_dir.join("binaries").join("aria2-moonhunt"),
        exe_dir.join("aria2c-x86_64-unknown-linux-gnu"),
        exe_dir.join("aria2c"),
        manifest_dir.join("binaries").join("aria2c-x86_64-unknown-linux-gnu"),
        std::path::PathBuf::from("/usr/lib/moonhunt/aria2-moonhunt"),
        std::path::PathBuf::from("/usr/lib/moonhunt/aria2c"),
    ];

    let found = candidates
        .into_iter()
        .find(|p| p.exists());

    // On Linux, also fall back to system PATH if no bundled binary was found.
    #[cfg(target_os = "linux")]
    let found = found.or_else(|| {
        for name in ["aria2-moonhunt", "aria2c"] {
            if let Ok(o) = std::process::Command::new("which").arg(name).output() {
                if o.status.success() {
                    let path = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    if !path.is_empty() {
                        let p = std::path::PathBuf::from(path);
                        if p.exists() { return Some(p); }
                    }
                }
            }
        }
        None
    });

    found.ok_or_else(|| "aria2c binary not found".to_string())
}

fn build_aria2_args(
    settings: &ProxySettings,
    session_path: &str,
) -> Vec<String> {
    let mut args = vec![
        "--enable-rpc".to_string(),
        format!("--rpc-listen-port={}", crate::state::effective_rpc_port(settings.rpc_port)),
        "--rpc-allow-origin-all=true".to_string(),
        format!("--max-concurrent-downloads={}", settings.max_concurrent),
        format!("--dir={}", settings.download_location),
        // Session is saved (for aria2's in-place resume) but never re-loaded via
        // --input-file. Re-importing the session file resurrects transfers that
        // ALREADY COMPLETED as fresh `active` tasks with the same gid, which then
        // collide with the completed row in the DB and make finished downloads
        // appear "active" again after a relaunch. In-flight resumes still work
        // through aria2's --continue + the frontend resume action.
        "--save-session".to_string(),
        session_path.to_string(),
        "--save-session-interval=30".to_string(),
        "--log-level=notice".to_string(),
        "--console-log-level=notice".to_string(),
        "--continue=true".to_string(),
    ];

    // Wire the "Verify Certificates" toggle to aria2c.
    // When disabled, skip the OCSP/CRL revocation check that fails instantly
    // on unstable connections (SChannel error 80092013).
    if !settings.verify_ssl {
        args.push("--check-certificate=false".to_string());
    }

    // aria2 rejects `--rpc-secret=` (empty string) and exits â€” only pass the
    // flag when a non-empty token is configured.
    if !ARIA2_RPC_TOKEN.is_empty() {
        args.push(format!("--rpc-secret={}", ARIA2_RPC_TOKEN));
    }

    let global_speed_limit = settings.global_max_download_speed();
    if global_speed_limit > 0 {
        let bytes = global_speed_limit as u64 * 1024;
        args.push(format!("--max-overall-download-limit={}", bytes));
        args.push(format!("--max-download-limit={}", bytes));
    } else {
        args.push("--max-overall-download-limit=0".to_string());
        args.push("--max-download-limit=0".to_string());
    }

    // aria2-moonhunt natively supports both http:// and socks5:// in --all-proxy
    // (including BitTorrent TCP peer connections).
    if (settings.proxy_type == "http" || settings.proxy_type == "socks5")
        && !settings.proxy_host.is_empty()
    {
        args.push(format!(
            "--all-proxy={}://{}:{}",
            settings.proxy_type, settings.proxy_host, settings.proxy_port
        ));
    }

    // BitTorrent / Magnet settings: DHT + bootstrap nodes + PEX + LPD so
    // magnet links can discover peers even without a working HTTP tracker.
    let dht_on = settings.torrent_dht_enabled.unwrap_or(true);
    args.push(format!("--enable-dht={}", dht_on));
    if dht_on {
        args.push("--enable-dht6=true".to_string());
        args.push("--dht-entry-point=router.bittorrent.com:6881".to_string());
        args.push("--dht-entry-point6=dht.transmissionbt.com:6881".to_string());
    }
    args.push("--bt-enable-lpd=true".to_string());
    args.push("--enable-peer-exchange=true".to_string());
    args.push("--bt-save-metadata=true".to_string());
    args.push("--bt-load-saved-metadata=true".to_string());
    if let Some(mc) = settings.torrent_max_connections {
        args.push(format!("--bt-max-peers={}", mc.clamp(1, 128)));
    }
    if settings.torrent_upload_limit_enabled.unwrap_or(false) {
        let up_kb = settings.torrent_upload_limit.unwrap_or(50);
        args.push(format!("--max-overall-upload-limit={}", up_kb as u64 * 1024));
    }

    args
}

/// Spawn aria2c with the given settings. Optionally kill existing processes first.
pub fn spawn_aria2(
    settings: &ProxySettings,
    app: &crate::ctx::AppHandle,
    kill_existing: bool,
) -> Result<String, String> {
    if kill_existing {
        kill_aria2c();
    }

    let data_dir = app
        .app_data_dir()
        .map_err(|e| format!("Could not resolve app data directory: {}", e))?;

    fs::create_dir_all(&data_dir).map_err(|e| format!("Failed to create data directory: {}", e))?;

    let session_file = if std::env::var("MOONHUNT_RPC_PORT").is_ok() {
        // Capture runs get a throwaway session file so a parity aria2c never
        // overwrites the live session record of the real app.
        data_dir.join("aria2-session-capture.txt")
    } else {
        data_dir.join("aria2-session.txt")
    };
    let session_path = session_file
        .to_str()
        .ok_or("Invalid session file path")?
        .replace('\\', "/");

    set_current_rpc_port(crate::state::effective_rpc_port(settings.rpc_port));

    let args = build_aria2_args(settings, &session_path);

    println!(
        "[*] Starting aria2c: max_speed={} KB/s, dir={}, concurrent={}",
        settings.max_download_speed, settings.download_location, settings.max_concurrent
    );

    let bin_path = resolve_aria2c_bin()?;
    println!("[*] Spawning aria2c from: {}", bin_path.display());

    let mut cmd = cmd_no_window(&bin_path.to_string_lossy());
    for arg in &args {
        cmd.arg(arg);
    }
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdin(std::process::Stdio::null());

    let child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn aria2c: {}", e))?;

    println!("[âœ“] Aria2 started! PID: {:?}", child.id());
    drop(child);
    Ok("success".to_string())
}
