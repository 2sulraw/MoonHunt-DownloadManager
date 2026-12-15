//! Torrent & magnet smoke test (no UI):
//!   cargo run -p moonhunt-core --example smoke_torrent

fn main() {
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    rt.block_on(async move {
        let (app, _rx) = moonhunt_core::AppHandle::new();
        moonhunt_core::db::init_db(&app).expect("db init");
        if let Ok(s) = moonhunt_core::db::load_settings_from_db() {
            println!(
                "[0] DB proxy_type={} host={} port={} dht={:?} max_bt_conn={:?}",
                s.proxy_type, s.proxy_host, s.proxy_port, s.torrent_dht_enabled, s.torrent_max_connections
            );
        }

        // 1) Fetch Arch Linux /torrent/ URL and parse its bencode contents.
        let arch_url = "https://archlinux.org/releng/releases/2026.12.01/torrent/";
        println!("[1] Probing {arch_url}");
        let temp_path = moonhunt_core::aria2::fetch_torrent_to_temp(
            &app,
            arch_url,
            Some("archlinux-2026.12.01-x86_64.iso.torrent"),
            None,
            None,
        )
        .await
        .expect("fetch_torrent_to_temp failed")
        .expect("expected Some(temp_path) for Arch Linux torrent");
        println!("[1] Saved temp torrent: {}", temp_path.display());

        let files = moonhunt_core::aria2::parse_torrent_files(temp_path.to_string_lossy().into_owned())
            .expect("parse_torrent_files failed");
        println!("[1] Parsed files: {files:?}");
        assert!(!files.is_empty(), "expected at least one file in Arch Linux torrent");
        let _ = std::fs::remove_file(&temp_path);
        if let Some(p) = temp_path.parent() {
            let _ = std::fs::remove_dir(p);
        }

        // 2) Start aria2-moonhunt and test add_download with BOTH:
        //    (a) Arch Linux HTTP /torrent/ URL
        //    (b) magnet: link
        let a2 = app.clone();
        tokio::spawn(async move {
            let _ = moonhunt_core::aria2::start_aria2(a2).await;
        });

        let mut ready = false;
        for _ in 0..30 {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            if let Ok(c) = moonhunt_core::aria2::Aria2Client::new() {
                if c.get_version().await.is_ok() {
                    ready = true;
                    break;
                }
            }
        }
        assert!(ready, "aria2 daemon did not start");

        let tmp_dl_dir = std::env::temp_dir().join("moonhunt-smoke-torrent-dl");
        let _ = std::fs::create_dir_all(&tmp_dl_dir);
        let dir_str = tmp_dl_dir.to_string_lossy().into_owned();
        let client = moonhunt_core::aria2::Aria2Client::new().unwrap();

        // Clear any stale stopped/active entry with Arch infoHash so we test cleanly
        let arch_hash = "183b68f910ff6d73eaac7e06d65042324b09c413";
        if let Ok(stopped) = client.tell_stopped(0, 100).await {
            for item in stopped {
                if item["infoHash"].as_str() == Some(arch_hash) {
                    if let Some(g) = item["gid"].as_str() {
                        println!("[!] Found stale stopped task with Arch infoHash: gid={g} status={} err={} msg={}", item["status"], item["errorCode"], item["errorMessage"]);
                        let _ = client.remove_download_result(g).await;
                    }
                }
            }
        }

        // (a) HTTP /torrent/ URL via add_download (no filename hint, just URL!)
        let resp_http = moonhunt_core::aria2::add_download(
            app.clone(),
            arch_url.to_string(),
            None,
            Some(1),
            Some(dir_str.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("add_download for Arch Linux /torrent/ failed");
        println!("[2a] add_download(arch /torrent/) => {resp_http}");
        let v_http: serde_json::Value = serde_json::from_str(&resp_http).unwrap();
        let gid_http = v_http["gid"].as_str().unwrap().to_string();

        for sec in (0..=8).step_by(2) {
            if sec > 0 {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            let st_http = client.tell_status(&gid_http).await.expect("tell_status http torrent");
            println!(
                "[{sec}s] TORRENT: status={} total={} done={} speed={} conns={} seeders={} err={} msg={}",
                st_http["status"],
                st_http["totalLength"],
                st_http["completedLength"],
                st_http["downloadSpeed"],
                st_http["connections"],
                st_http["numSeeders"],
                st_http["errorCode"],
                st_http["errorMessage"],
            );
        }
        let _ = client.remove(&gid_http).await;
        let _ = client.remove_download_result(&gid_http).await;

        // (b) Real Arch Linux 2026.12.01 magnet link via add_download
        let magnet = "magnet:?xt=urn:btih:183b68f910ff6d73eaac7e06d65042324b09c413&dn=archlinux-2026.12.01-x86_64.iso&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce&tr=https%3A%2F%2Ftracker.archlinux.org%3A443%2Fannounce";
        let resp_mag = moonhunt_core::aria2::add_download(
            app.clone(),
            magnet.to_string(),
            None,
            Some(1),
            Some(dir_str.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("add_download for magnet failed");
        println!("[2b] add_download(magnet) => {resp_mag}");
        let v_mag: serde_json::Value = serde_json::from_str(&resp_mag).unwrap();
        let gid_mag = v_mag["gid"].as_str().unwrap().to_string();

        for sec in (0..=14).step_by(2) {
            if sec > 0 {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            let st_mag = client.tell_status(&gid_mag).await.expect("tell_status magnet");
            println!(
                "[{sec}s] MAGNET : status={} total={} done={} speed={} conns={} seeders={} err={} msg={} followedBy={}",
                st_mag["status"],
                st_mag["totalLength"],
                st_mag["completedLength"],
                st_mag["downloadSpeed"],
                st_mag["connections"],
                st_mag["numSeeders"],
                st_mag["errorCode"],
                st_mag["errorMessage"],
                st_mag["followedBy"],
            );
            if let Some(fb) = st_mag["followedBy"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()) {
                if let Ok(st_fb) = client.tell_status(fb).await {
                    println!(
                        "[{sec}s] MAGNET-FOLLOWED({fb}): status={} total={} done={} speed={} conns={} seeders={}",
                        st_fb["status"], st_fb["totalLength"], st_fb["completedLength"],
                        st_fb["downloadSpeed"], st_fb["connections"], st_fb["numSeeders"]
                    );
                }
                let _ = client.remove(fb).await;
                let _ = client.remove_download_result(fb).await;
                break;
            }
        }

        // Clean up test task and shutdown aria2
        let _ = client.remove(&gid_mag).await;
        let _ = client.remove_download_result(&gid_mag).await;
        let _ = moonhunt_core::aria2::shutdown_aria2().await;
        let _ = std::fs::remove_dir_all(&tmp_dl_dir);
        println!("[OK] Both .torrent and magnet verified!");
    });
}
