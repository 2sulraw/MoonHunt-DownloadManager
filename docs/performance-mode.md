# Performance Mode

**Performance Mode** (`Settings → Performance`) replaces the legacy Tauri/WebView2 *Hardware Acceleration* toggle with `egui`/`eframe`-native optimizations that reduce CPU, GPU, and RAM usage immediately without requiring a restart.

## What It Does

1. **Reduce Animations (Low-Power UI)**
   - Sets `egui::Style::animation_time` to `0.0` across all themes via `ctx.all_styles_mut(...)` (instead of `0.083s`).
   - Disables card click-ripple animations (`card_ripple`, `gh_card_ripple`) and hover-transition repaints so idle and hover CPU/GPU usage stay minimal.

2. **Low-Memory Mode**
   - Skips loading and decoding thumbnail/avatar image textures for Download cards (`preview::draw_file_preview`), GitHub Repo cards (`github_ui::draw_avatar`), and YouTube cards (`youtube_ui::draw_thumbnail`), rendering lightweight vector/icon placeholders instead.
   - Calls Windows `SetProcessWorkingSetSize` (`trim_working_set()`) when Performance Mode is enabled to release unused resident pages back to the OS.

> [!NOTE]
> `eframe 0.37`'s `NativeOptions` (with the `glow` renderer) does not expose a `vsync` toggle, so VSync remains managed by the platform graphics driver.

## Persistence & Implementation

- **Setting field**: `ProxySettings::performance_mode: bool` (defaults to `false`) in `crates/core/src/state.rs`, persisted via SQLite.
- **Settings UI**: `Settings → Performance` (`app/src/screens/settings.rs`, switch ID `"st-perfmode"`).
- **Runtime sync**: `App::sync_theme` in `app/src/main.rs`.
