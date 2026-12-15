# MoonHunt 0.0.9 — Changelog

## ✨ New Features

### 1. GitHub Repository Cards
- Added dedicated, interactive **GitHub Repository cards** directly inside the **Downloads** screen (`app/src/github_ui.rs`, `crates/core/src/github.rs`).
- Displays rounded owner avatars, star/fork/watcher counts, language, branch/tag/release selector, **Source ZIP / TAR.GZ** and **Release Asset** downloads, and a **Mini Repo Details** modal (Markdown README viewer with CJK/symbol/emoji font fallback, file tree, latest commit, license, and full contributors list).
- Integrated in-card download progress into the dropdown bar (splitting 50/50 when Source and Release download simultaneously) with percentage, byte progress, speed, and frosted-blur hover Pause/Resume and Cancel controls while respecting the global speed limit.
- Added a **Batch Version/Source Picker** modal with custom rounded checkboxes to queue multiple releases/assets into a repo-named download group.
- Added **Compact List** mode (expandable/collapsible rows), a right-click context menu (open folder, change save location via dedicated modal, clear card history), and top-bar search support.
- Isolated card history scroll areas so scrolling inside a card does not scroll the outer Downloads page.

### 2. YouTube Cards & Settings → Media Consolidation
- Removed the standalone **Media** sidebar page and consolidated `yt-dlp`, EJS, JS Runtime (`QuickJS`, `Node.js`, `Deno`, `Bun`, system `node`), `FFmpeg`/`MP4Box`, and default cookie-browser settings into a redesigned **Settings → Media** section.
- Routed YouTube URLs from **New Download** into persistent **YouTube cards** (`app/src/youtube_ui.rs`) with async thumbnail loading (`maxresdefault` → `hqdefault` fallback), full RTL/Persian title shaping, cookie-browser selector, quality selector with real file sizes, quality-tagged output filenames, 2-second extended hover preview tooltips, in-card progress with hover Pause/Cancel, and grouped multi-format downloads.
- Added automatic cookie-less scan fallback in `scan_yt_formats` when browser cookie databases are locked, stale, or missing.
- Added **New Download** modal readiness indicators that warn if `yt-dlp`/JS runtime/merger tools are missing and provide a quick jump button to **Settings → Media**.
- Added **Compact List** mode, a right-click context menu (open folder, change save location, clear card history), and top-bar search support for YouTube cards.

### 3. `aria2-moonhunt` Engine, BitTorrent & Proxy Improvements
- Replaced the stock Windows `aria2c.exe` sidecar with **`aria2-moonhunt.exe` (`v1.0.2`)** (bundled automatically next to `moonhunt.exe` by `app/build.rs` and packaged in the NSIS installer) and displayed its version in **Settings → Aria2c**.
- Enabled native **HTTP and SOCKS5** `--all-proxy` support in `aria2-moonhunt` (including BitTorrent TCP peer connections).
- Added BitTorrent peer-discovery flags (`--enable-dht`, `--enable-dht6`, bootstrap DHT nodes, `--bt-enable-lpd=true`, `--enable-peer-exchange=true`) and metadata persistence (`--bt-save-metadata=true`, `--bt-load-saved-metadata=true`).
- Added automatic `.torrent` detection for HTTP/HTTPS URLs (such as Arch Linux torrent links) via URL probing and `Content-Disposition` headers, plus `.torrent` / magnet handling in the browser-extension pending flow.
- Distinguished **`MAGNET`** vs **`TORRENT`** badges and Details modal metadata (including truncated magnet link with full hover tooltip & copy button, `.torrent` file path with copy/change/delete actions, `Created` timestamp, and active global proxy indicator).
- Added full **Seeding** support: live **Leechers** count (`aria2.getPeers`), upload speed, seeding progress bar, and **Stop Seeding / Start Seeding** controls without re-downloading completed files or duplicating/flickering metadata cards.
- Added a **Live Status Log** in the bottom-right corner of download cards (e.g. `Connecting...`, `Handshaking with server...`, `Downloading from N peers...`).
- Fixed global speed limit enforcement (`--max-overall-download-limit` and `--max-download-limit`) and `reqwest` fallback speed-limit / `GID` handoff tracking.

### 4. Home Dashboard Updates
- **Live Upload Speed**: Replaced the hardcoded `0 B/s` upload readout in the Speed Card with live aggregated upload speed (`arrow_upward`).
- **Seeding Visibility**: Included `Seeding` tasks in Active download counts, Speed Card totals, and the **Active Downloads** panel (purple progress bar + `Seeding · ↑ speed · size`).
- **Source Labels & Relative Time**: **Recent Activity** now displays `Magnet`, `Torrent`, `YouTube`, or `HTTP` instead of hardcoded `aria2`, with fixed relative time formatting (`m ago`, `h ago`, `d ago`).

### 5. UI, Toolbar & Navigation Enhancements
- **Middle-Click Autoscroll**: Browser-style autoscroll on middle mouse button press (`Button 3`), without triggering left-click actions and properly scoped inside GitHub/YouTube card history lists.
- **Source Filter Dropdown**: Added a toolbar dropdown on **Downloads** to filter between `View All`, `GitHub`, and `YouTube`.
- **Dual-Mode Clear History**: Left-click clears history; right-click toggles file-deletion mode (stops active downloads/seeding and deletes files on disk).
- **Zero-Shift Overlay Scrollbar**: Configured the Downloads `ScrollArea` as a top-layer overlay (`floating_allocated_width = 0.0`) so scrollbar appearance/disappearance never shifts cards or headers by even 1px.
- **New Download Modal Refinements**: Replaced automatic clipboard pasting with an explicit **Paste** button (for both URL and Torrent/Magnet inputs), pinned the `URL` / `Torrent` switcher above the scroll area, removed redundant Torrent connection count controls, locked modal height across tab switches, and added a `1–64` typed/stepper Connections input for URL downloads.
- **Global Search & Input Polish**: Added a `×` clear button to the search bar, fixed `TextEdit` neutral text colors, and included GitHub/YouTube cards in search results.
- **File & Shell Icon Previews**: Added async thumbnail and native file-type preview tiles (`app/src/ui/preview.rs`) on download cards.
- **Unified Sorting & Grab Mode**: Integrated GitHub and YouTube cards into `DlEntry` (`grouped_entries`, `manual_layout`, `drop_card`) for consistent sorting and drag-and-drop reordering.

---

## ⚡ Performance & Memory Optimizations
- **Performance Mode (`Settings → Performance`)**: Replaced the legacy Tauri *Hardware Acceleration* setting with `egui`-native **Performance Mode** (disables UI animations & card ripples, skips thumbnail/avatar decoding, and trims working-set memory; documented in `docs/performance-mode.md`).
- **Automatic Working-Set Trimming**: Scheduled `trim_working_set()` (`SetProcessWorkingSetSize`) after cold start (~3s), after switching screens/settings tabs or closing the Details modal (~1.0–1.2s), and periodically every 30s while idle—reducing settled Working Set RAM from **~79 MB** down to **~13 MB**.
- **Off-Screen Resource Eviction**: Evicts download preview `TextureHandle`s (`preview::release_textures`) when leaving **Downloads**, language flag textures (`flags::release_textures`) when leaving **Settings → General**, `sysinfo::System` snapshots (`fs_ops::release_perf_system`) when leaving **Settings → Performance**, and GitHub README textures on modal close.
- **Zero-Lag Page Switching**: Narrowed on-demand read-only memory-mapped CJK font loading (`msyh.ttc`, `msgothic.ttc`) so it only runs on **Settings → General**, `ja`/`zh` locales, or CJK GitHub READMEs; capped `max_passes` to `2` on normal screens (`4` only when the `egui_taffy` Details modal is open); and added immediate `ctx.request_repaint()` on screen/tab transitions.

---

## 🐛 Bug Fixes
- Fixed application crash when double-clicking Persian/RTL YouTube titles.
- Fixed titlebar **Restore-Drag** lockup after maximizing and restoring the window, preserving cursor alignment when dragging out of maximized state.
- Fixed duplicate widget ID collision (`system-node` / `system-ffmpeg`) when selecting `QuickJS` in **Settings → Media**.
- Fixed `GID is not found` errors when pausing downloads, duplicate `reqwest-%` database rows (`init_db` cleanup), and downloads staying stuck in `Active` after completion.
- Fixed browser-extension `pause`/`resume` control (`crates/core/src/extension/mod.rs`) and ensured Spotify list clearing cancels live `yt-dlp-direct-*` downloads (`app/src/screens/spotify/mod.rs`).
- Fixed Addon screen getting stuck in a reload loop when backend addon listing returns an error (`app/src/screens/addon.rs`).
- Fixed Group dialog clearing pending items on close/Esc and allowing `0` to clear group speed limits (`app/src/group_dialogs.rs`).
- Fixed Hash Verification modal hiding the computed hash when no expected hash is entered (`app/src/download_dialogs.rs`).
- Fixed GitHub card hover shifting neighboring cards, missing contributors in the Repo modal, and Compact List / Expanded card width and gap alignment.
- Fixed top-corner rounding artifact on the Files box in the Details modal.

---

## 📦 Release Artifacts (v0.0.9)

### Windows (x64)
- `moonhunt_0.0.9_x64-setup.exe` — per-machine NSIS installer (bundles `moonhunt.exe` and `aria2-moonhunt.exe`).

### Linux (x86_64, glibc 2.35+ / Ubuntu 22.04+)
- `moonhunt_0.0.9_amd64.deb` — Debian/Ubuntu
- `moonhunt-0.0.9-1.x86_64.rpm` — Fedora/RHEL
- `moonhunt_0.0.9_amd64.AppImage` — portable AppImage

### Arch Linux (x86_64)
- `moonhunt-0.0.9-1-x86_64.pkg.tar.xz` — prebuilt package (`sudo pacman -U moonhunt-0.0.9-1-x86_64.pkg.tar.xz`)
- From source: download `PKGBUILD`, `moonhunt.install`, and `moonhunt-0.0.9-source.tar.gz` into one folder and run `makepkg -si`.
- License: GPL-3.0-only.
