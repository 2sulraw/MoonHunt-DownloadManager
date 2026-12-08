//! Theme installation: fonts + `egui::Style` for both modes.
//!
//! This is the layer that makes the app stop looking like stock egui — every
//! widget surface, corner radius, spacing and text style is driven from
//! MoonKit tokens.

use egui::{FontData, FontDefinitions, FontFamily, TextStyle, Visuals};
use crate::ui::tokens::{spacing, typography, Mode, RADIUS_CARD, RADIUS_CONTROL};

/// Install MoonKit fonts: Nunito primary (Latin), Vazirmatn fallback
/// (Persian), plus real-semibold/bold families for headings and card titles.
pub fn install_fonts(ctx: &egui::Context) {
    // `apply` runs again on every theme/accent flip; the font data must not be
    // rebuilt each time.
    let done = egui::Id::unique("moonkit-fonts-installed");
    if ctx.data(|d| d.get_temp::<bool>(done).unwrap_or(false)) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(done, true));
    ctx.set_fonts(font_defs());
}

/// The zh/ja system fonts are ~29 MB of resident font data, so they are not
/// part of [`install_fonts`]. Call this before painting CJK text (a ja/zh
/// locale, or the language cards); it re-installs the fonts once, which costs
/// one frame of relayout.
#[cfg_attr(not(test), allow(dead_code))]
pub fn install_cjk_fonts(ctx: &egui::Context) {
    install_extra_fonts(ctx, true, true, false);
}

/// Install optional system fonts on demand:
/// - `include_cjk`: `msyh.ttc` (~18.8 MB) for Chinese / Hanzi / Kanji
/// - `include_ja`: `msgothic.ttc` (~8.6 MB) for Japanese Kana
/// - `include_symbols`: `seguisym.ttf` + `seguiemj.ttf` (~14.7 MB) for README symbols/emoji
pub fn install_extra_fonts(
    ctx: &egui::Context,
    include_cjk: bool,
    include_ja: bool,
    include_symbols: bool,
) {
    if !include_cjk && !include_symbols {
        return;
    }
    let done = egui::Id::unique("moonkit-cjk-installed");
    let cjk_id = egui::Id::unique("moonkit-extra-cjk");
    let ja_id = egui::Id::unique("moonkit-cjk-ja");
    let sym_id = egui::Id::unique("moonkit-extra-sym");
    let prev_done = ctx.data(|d| d.get_temp::<bool>(done).unwrap_or(false));
    let prev_cjk = ctx.data(|d| d.get_temp::<bool>(cjk_id).unwrap_or(false));
    let prev_ja = ctx.data(|d| d.get_temp::<bool>(ja_id).unwrap_or(false));
    let prev_sym = ctx.data(|d| d.get_temp::<bool>(sym_id).unwrap_or(false));
    if prev_done && (!include_cjk || prev_cjk) && (!include_ja || prev_ja) && (!include_symbols || prev_sym) {
        return;
    }
    // Base families first, so a ja/zh start-up cannot be overridden later.
    install_fonts(ctx);
    ctx.data_mut(|d| {
        d.insert_temp(done, true);
        d.insert_temp(cjk_id, prev_cjk || include_cjk);
        d.insert_temp(ja_id, prev_ja || include_ja);
        d.insert_temp(sym_id, prev_sym || include_symbols);
    });

    let mut defs = font_defs();
    let mut cjk = Vec::new();
    let mut paths: Vec<(&str, &str)> = Vec::new();
    if include_cjk || prev_cjk {
        paths.push(("cjk-zh", r"C:\Windows\Fonts\msyh.ttc"));
    }
    if include_ja || prev_ja {
        paths.push(("cjk-ja", r"C:\Windows\Fonts\msgothic.ttc"));
    }
    for (name, path) in paths {
        if let Some(fd) = system_font(path) {
            defs.font_data.insert(name.to_owned(), fd.into());
            cjk.push(name.to_owned());
        }
    }
    for fam in [
        FontFamily::Proportional,
        typography::semibold_family(),
        typography::bold_family(),
    ] {
        if let Some(list) = defs.families.get_mut(&fam) {
            list.extend(cjk.iter().cloned());
        }
    }

    #[cfg(target_os = "windows")]
    if include_symbols || prev_sym {
        let mut sym_fonts = Vec::new();
        for (name, path) in [
            ("sys-symbol", r"C:\Windows\Fonts\seguisym.ttf"),
            ("sys-emoji", r"C:\Windows\Fonts\seguiemj.ttf"),
        ] {
            if let Some(fd) = system_font(path) {
                defs.font_data.insert(name.to_owned(), fd.into());
                sym_fonts.push(name.to_owned());
            }
        }
        for fam in [
            FontFamily::Proportional,
            FontFamily::Monospace,
            typography::semibold_family(),
            typography::bold_family(),
        ] {
            if let Some(list) = defs.families.get_mut(&fam) {
                list.extend(sym_fonts.iter().cloned());
            }
        }
    }

    ctx.set_fonts(defs);
    ctx.request_repaint();
}

/// System fonts are memory-mapped read-only instead of copied onto the heap:
/// the pages are file-backed (shareable, reclaimable by the OS) so they never
/// count as private memory, and only the glyph tables actually touched are
/// paged in. Each file is mapped once per process and reused across
/// install/release cycles.
fn system_font(path: &'static str) -> Option<FontData> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static MAPS: OnceLock<Mutex<HashMap<&'static str, &'static [u8]>>> = OnceLock::new();
    let mut maps = MAPS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(bytes) = maps.get(path) {
        return Some(FontData::from_static(bytes));
    }
    let bytes = map_file_readonly(path)?;
    maps.insert(path, bytes);
    Some(FontData::from_static(bytes))
}

#[cfg(windows)]
fn map_file_readonly(path: &str) -> Option<&'static [u8]> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            sa: *const c_void,
            disposition: u32,
            flags: u32,
            template: isize,
        ) -> isize;
        fn GetFileSizeEx(h: isize, size: *mut i64) -> i32;
        fn CreateFileMappingW(
            h: isize,
            sa: *const c_void,
            protect: u32,
            size_hi: u32,
            size_lo: u32,
            name: *const u16,
        ) -> isize;
        fn MapViewOfFile(map: isize, access: u32, off_hi: u32, off_lo: u32, len: usize) -> *mut c_void;
        fn CloseHandle(h: isize) -> i32;
    }
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 0x1;
    const OPEN_EXISTING: u32 = 3;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const PAGE_READONLY: u32 = 0x02;
    const FILE_MAP_READ: u32 = 0x04;

    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let file = CreateFileW(
            wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            0,
        );
        if file == -1 {
            return None;
        }
        let mut size = 0i64;
        if GetFileSizeEx(file, &mut size) == 0 || size <= 0 {
            CloseHandle(file);
            return None;
        }
        let map = CreateFileMappingW(file, std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null());
        CloseHandle(file);
        if map == 0 {
            return None;
        }
        let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0);
        CloseHandle(map); // the view keeps the section alive
        if view.is_null() {
            return None;
        }
        // Intentionally never unmapped: cached in `system_font` for the process.
        Some(std::slice::from_raw_parts(view as *const u8, size as usize))
    }
}

#[cfg(not(windows))]
fn map_file_readonly(path: &str) -> Option<&'static [u8]> {
    std::fs::read(path).ok().map(|v| &*Box::leak(v.into_boxed_slice()))
}

/// Drop optional system fonts again so memory is not held after leaving the
/// screen/modal that needed them. No-op when they were never installed.
pub fn release_cjk_fonts(ctx: &egui::Context) -> bool {
    let done = egui::Id::unique("moonkit-cjk-installed");
    if !ctx.data(|d| d.get_temp::<bool>(done).unwrap_or(false)) {
        return false;
    }
    ctx.data_mut(|d| {
        d.insert_temp(done, false);
        d.insert_temp(egui::Id::unique("moonkit-extra-cjk"), false);
        d.insert_temp(egui::Id::unique("moonkit-cjk-ja"), false);
        d.insert_temp(egui::Id::unique("moonkit-extra-sym"), false);
    });
    ctx.set_fonts(font_defs());
    true
}

fn font_defs() -> FontDefinitions {
    let mut defs = FontDefinitions::default();

    defs.font_data.insert(
        "nunito".to_owned(),
        FontData::from_static(include_bytes!("../assets/fonts/Nunito-Regular.ttf")).into(),
    );
    defs.font_data.insert(
        "vazirmatn".to_owned(),
        FontData::from_static(include_bytes!("../assets/fonts/Vazirmatn-Regular.ttf")).into(),
    );
    defs.font_data.insert(
        "nunito-semibold".to_owned(),
        FontData::from_static(include_bytes!("../assets/fonts/Nunito-SemiBold.ttf")).into(),
    );
    defs.font_data.insert(
        "nunito-bold".to_owned(),
        FontData::from_static(include_bytes!("../assets/fonts/Nunito-Bold.ttf")).into(),
    );
    // Material Icons family (same font the old app loads via ligatures).
    defs.font_data.insert(
        crate::ui::icons::FAMILY.to_owned(),
        FontData::from_static(crate::ui::icons::FONT_BYTES).into(),
    );
    defs.families.insert(
        FontFamily::Name(crate::ui::icons::FAMILY.into()),
        vec![crate::ui::icons::FAMILY.to_owned()],
    );

    // Proportional: Nunito first, Vazirmatn as Persian/fallback, then defaults.
    let prop = defs.families.get_mut(&FontFamily::Proportional).unwrap();
    prop.insert(0, "vazirmatn".to_owned());
    prop.insert(0, "nunito".to_owned());

    // Dedicated families for weight control on titles/buttons.
    defs.families.insert(
        typography::semibold_family(),
        vec!["nunito-semibold".to_owned(), "vazirmatn".to_owned()],
    );
    defs.families.insert(
        typography::bold_family(),
        vec!["nunito-bold".to_owned(), "vazirmatn".to_owned()],
    );

    // Monospace keeps egui's font (box-drawing glyphs) + fallback.
    defs.families
        .get_mut(&FontFamily::Monospace)
        .unwrap()
        .push("vazirmatn".to_owned());

    defs
}

/// Push the whole MoonKit look onto `ctx`'s style for `mode`.
pub fn apply(ctx: &egui::Context, mode: Mode) {
    let p = crate::ui::widgets::pal();
    install_fonts(ctx);

    // 0.34 renamed Context::style/set_style to global_style/set_global_style
    // (0.35 removed the old names).
    let mut style = (*ctx.global_style()).clone();
    style.visuals = visuals_for(&p, mode);
    style.text_styles = text_styles().into_iter().collect();

    // Layout rhythm (4pt grid).
    style.spacing.item_spacing = egui::vec2(spacing::S, spacing::S);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.icon_width = 20.0;
    style.spacing.icon_width_inner = 16.0;
    style.spacing.icon_spacing = 4.0;
    style.spacing.menu_margin = egui::Margin::same(6);
    style.spacing.combo_width = 140.0;
    style.interaction.tooltip_delay = 0.25;

    // `::-webkit-scrollbar`: 4px accent thumb, transparent track. The bar
    // rests at 4px and bulges to 10px when the pointer nears it, so it is easy
    // to grab. `floating_allocated_width` keeps the 4px content gutter, so the
    // layout matches the WebView exactly.
    let sc = &mut style.spacing.scroll;
    sc.floating = true;
    sc.foreground_color = true;
    sc.floating_width = 4.0;
    sc.bar_width = 10.0;
    sc.floating_allocated_width = 4.0;
    sc.bar_inner_margin = 0.0;
    sc.bar_outer_margin = 0.0;
    sc.dormant_handle_opacity = 1.0;
    sc.active_handle_opacity = 1.0;
    sc.interact_handle_opacity = 1.0;
    sc.dormant_background_opacity = 0.0;
    sc.active_background_opacity = 0.0;
    sc.interact_background_opacity = 0.0;

    ctx.set_global_style(style);
}

fn visuals_for(p: &crate::ui::tokens::Palette, mode: Mode) -> Visuals {
    let mut v = match mode {
        Mode::Light => Visuals::light(),
        Mode::Dark | Mode::LinearDark => Visuals::dark(),
    };

    // Surfaces
    v.panel_fill = p.bg_primary;
    v.window_fill = p.bg_card;
    // Scrollbar track is painted with `extreme_bg_color` when the bar is
    // solid — the old app's `::-webkit-scrollbar-track` is transparent.
    v.extreme_bg_color = egui::Color32::TRANSPARENT;
    v.faint_bg_color = p.hover_veil;
    v.code_bg_color = p.bg_card_inset;
    v.window_corner_radius = egui::CornerRadius::same(RADIUS_CARD);

    // Scrollbar thumb: `::-webkit-scrollbar-thumb {background: var(--scrollbar-thumb)}`
    // — the accent in dark, `rgba(20,24,34,.25)` in light.
    // egui picks the handle color from `widgets.{active,hovered,inactive}
    // .fg_stroke` (foreground_color=true); no native widgets are used, so
    // repointing them is safe and keeps the thumb accent-colored on hover.
    let thumb = if p.is_light {
        egui::Color32::from_rgba_unmultiplied(20, 24, 34, 64)
    } else {
        p.accent
    };
    v.widgets.noninteractive.bg_fill = p.bg_card;
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, thumb);
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, p.border);
    v.widgets.inactive.bg_fill = p.bg_card_inset;
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, thumb);
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, p.border);
    v.widgets.hovered.bg_fill = p.hover_veil;
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, thumb);
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, p.border_strong);

    // Controls: soft corners everywhere, accent on interaction.
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = egui::CornerRadius::same(RADIUS_CONTROL);
    }
    v.widgets.active.bg_fill = p.hover_veil;
    v.widgets.active.fg_stroke = egui::Stroke::new(1.0, thumb);

    v.selection.bg_fill = p.accent.linear_multiply(0.35);
    v.selection.stroke = egui::Stroke::new(1.0, p.accent);
    v.hyperlink_color = p.accent;

    v
}

/// Text style table — Heading/card titles use the real-bold Nunito family.
pub fn text_styles() -> [(TextStyle, egui::FontId); 5] {
    [
        (TextStyle::Heading, typography::heading()),
        (TextStyle::Body, typography::body()),
        (TextStyle::Button, typography::body()),
        (TextStyle::Small, typography::small()),
        (TextStyle::Monospace, typography::mono()),
    ]
}

pub const RAIL_W: f32 = spacing::RAIL_W;

#[cfg(test)]
mod tests {
    use super::*;

    fn cjk_width(ctx: &egui::Context) -> f32 {
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear(); // epaint panics if a delta is dropped unapplied
        ctx.fonts_mut(|f| {
            f.layout_no_wrap(
                "中文".to_owned(),
                egui::FontId::proportional(16.0),
                egui::Color32::WHITE,
            )
            .size()
            .x
        })
    }

    /// The system CJK fonts are the app's single largest allocation; they must
    /// cost nothing until something actually paints CJK.
    #[test]
    fn cjk_fonts_cost_nothing_until_asked() {
        if !std::path::Path::new(r"C:\Windows\Fonts\msyh.ttc").exists() {
            return; // stripped Windows image: nothing to load
        }
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let tofu = cjk_width(&ctx);
        install_cjk_fonts(&ctx);
        let real = cjk_width(&ctx);
        assert!(real > tofu + 10.0, "CJK glyphs did not arrive: {tofu} -> {real}");
        install_cjk_fonts(&ctx); // one-shot: no second re-install
        assert_eq!(cjk_width(&ctx), real);
        // Leaving the screen that needed them must give the memory back.
        release_cjk_fonts(&ctx);
        assert!(
            (cjk_width(&ctx) - tofu).abs() < 0.5,
            "CJK fonts were not released"
        );
        release_cjk_fonts(&ctx); // no-op when already released
        assert!((cjk_width(&ctx) - tofu).abs() < 0.5);
    }
}

