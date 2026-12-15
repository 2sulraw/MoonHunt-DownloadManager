//! File preview thumbnails for the "New look" download card.
//!
//! - Image files (`.jpg`, `.jpeg`, `.png`, `.webp`, `.gif`, `.bmp`) on disk are
//!   decoded on a background thread, center-cropped to a square, resized, and
//!   alpha-masked with rounded corners.
//! - Other files (`.exe`, `.zip`, `.msi`, `.pdf`, `.mp4`, etc.) extract the
//!   native Windows shell icon (64×64 via `PrivateExtractIconsW` for `.exe`/`.ico`,
//!   or 32×32 via `SHGetFileInfoW`) and render it inside a rounded preview tile.
//! - While loading or when unavailable, a styled category icon + extension badge
//!   is painted inside the rounded preview box.

use crate::ui::icons as mi;
use crate::ui::tokens::Palette;
use crate::ui::widgets as mk;
use egui::{Align2, Color32, ColorImage, CornerRadius, FontId, Rect, Stroke, StrokeKind, TextureHandle, pos2, vec2};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

const THUMB_PX: u32 = 96;

enum Entry {
    Loading,
    ImageThumb(ColorImage),
    ShellIcon(ColorImage),
    Uploaded,
    None,
}

static CACHE: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<String, Entry>> {
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Evicts uploaded preview textures and decoded thumbnails when leaving the
/// Downloads screen so off-screen image buffers do not stay resident.
pub fn release_textures(ctx: &egui::Context) {
    let keys: Vec<String> = {
        let mut map = cache().lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<String> = map.keys().cloned().collect();
        map.retain(|_, v| matches!(v, Entry::Loading));
        keys
    };
    if !keys.is_empty() {
        ctx.data_mut(|d| {
            for key in keys {
                d.remove::<(bool, TextureHandle)>(egui::Id::unique(("dl-preview-tex", &key)));
            }
        });
    }
}

fn file_ext(path: &str, filename: &str) -> String {
    let source = if !filename.is_empty() { filename } else { path };
    Path::new(source)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn is_image_ext(ext: &str) -> bool {
    matches!(ext, "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp")
}

fn category_style(ext: &str, p: &Palette) -> (&'static str, Color32) {
    match ext {
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "svg" | "ico" => {
            ("image", Color32::from_rgb(0x38, 0xbd, 0xf8))
        }
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "iso" => {
            ("folder_zip", Color32::from_rgb(0xf5, 0x9e, 0x0b))
        }
        "exe" | "msi" | "appimage" | "dmg" | "deb" | "rpm" => {
            ("apps", p.accent_strong)
        }
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "flv" => {
            ("movie", Color32::from_rgb(0xf4, 0x3f, 0x5e))
        }
        "mp3" | "flac" | "wav" | "ogg" | "aac" | "m4a" | "opus" => {
            ("music_note", Color32::from_rgb(0xa8, 0x55, 0xf7))
        }
        "pdf" | "doc" | "docx" | "txt" | "md" | "epub" => {
            ("description", Color32::from_rgb(0x10, 0xb9, 0x81))
        }
        _ => ("insert_drive_file", p.text_muted),
    }
}

/// Paint a rounded file preview in `rect` for the given download `path` & `filename`.
pub fn draw_file_preview(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    rect: Rect,
    path: &str,
    filename: &str,
    corner_radius: u8,
    p: &Palette,
) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let ext = file_ext(path, filename);
    let exists = !path.is_empty() && Path::new(path).is_file();
    let cache_key = if exists {
        format!("file:{path}")
    } else if !ext.is_empty() {
        format!("ext:{ext}")
    } else {
        String::new()
    };

    if !cache_key.is_empty() {
        let tex_id = egui::Id::unique(("dl-preview-tex", &cache_key));
        if let Some((is_full_thumb, tex)) =
            ctx.data_mut(|d| d.get_temp::<(bool, TextureHandle)>(tex_id))
        {
            paint_loaded_preview(ui, rect, &tex, is_full_thumb, &ext, corner_radius, p);
            return;
        }

        enum Action {
            Spawn,
            Upload(bool, ColorImage),
            Skip,
        }

        let action = {
            let mut map = cache().lock().unwrap_or_else(|e| e.into_inner());
            if matches!(
                map.get(&cache_key),
                Some(Entry::ImageThumb(_)) | Some(Entry::ShellIcon(_))
            ) {
                match map.insert(cache_key.clone(), Entry::Uploaded) {
                    Some(Entry::ImageThumb(img)) => Action::Upload(true, img),
                    Some(Entry::ShellIcon(img)) => Action::Upload(false, img),
                    _ => Action::Skip,
                }
            } else {
                match map.get(&cache_key) {
                    None => {
                        map.insert(cache_key.clone(), Entry::Loading);
                        Action::Spawn
                    }
                    _ => Action::Skip,
                }
            }
        };

        match action {
            Action::Upload(is_full_thumb, color_img) => {
                let tex = ctx.load_texture(
                    format!("preview-{cache_key}"),
                    color_img,
                    egui::TextureOptions::LINEAR,
                );
                ctx.data_mut(|d| d.insert_temp(tex_id, (is_full_thumb, tex.clone())));
                paint_loaded_preview(ui, rect, &tex, is_full_thumb, &ext, corner_radius, p);
                return;
            }
            Action::Spawn => {
                let key_bg = cache_key.clone();
                let path_bg = path.to_owned();
                let ext_bg = ext.clone();
                let ctx_bg = ctx.clone();
                std::thread::spawn(move || {
                    let entry = load_entry(&path_bg, &ext_bg, exists);
                    {
                        let mut map = cache().lock().unwrap_or_else(|e| e.into_inner());
                        map.insert(key_bg, entry);
                    }
                    ctx_bg.request_repaint();
                });
            }
            Action::Skip => {}
        }
    }

    paint_fallback_preview(ui, rect, &ext, corner_radius, p);
}

fn paint_loaded_preview(
    ui: &mut egui::Ui,
    rect: Rect,
    tex: &TextureHandle,
    is_full_thumb: bool,
    ext: &str,
    corner_radius: u8,
    p: &Palette,
) {
    if is_full_thumb {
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
    } else {
        let (_, cat_col) = category_style(ext, p);
        let bg = mk::blend(p.bg_surface, cat_col, 0.10);
        ui.painter()
            .rect_filled(rect, CornerRadius::same(corner_radius), bg);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(corner_radius),
            Stroke::new(1.0, mk::blend(p.border, cat_col, 0.22)),
            StrokeKind::Inside,
        );
        let icon_sz = (rect.width() * 0.52).clamp(28.0, 48.0);
        let icon_center = if ext.is_empty() {
            rect.center()
        } else {
            pos2(rect.center().x, rect.center().y - 7.0)
        };
        let icon_rect = Rect::from_center_size(icon_center, vec2(icon_sz, icon_sz));
        ui.painter().image(
            tex.id(),
            icon_rect,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        if !ext.is_empty() {
            paint_ext_badge(ui, rect, ext, cat_col, p);
        }
    }
}

fn paint_fallback_preview(
    ui: &mut egui::Ui,
    rect: Rect,
    ext: &str,
    corner_radius: u8,
    p: &Palette,
) {
    let (icon, cat_col) = category_style(ext, p);
    let bg = mk::blend(p.bg_surface, cat_col, 0.12);
    ui.painter()
        .rect_filled(rect, CornerRadius::same(corner_radius), bg);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(corner_radius),
        Stroke::new(1.0, mk::blend(p.border, cat_col, 0.25)),
        StrokeKind::Inside,
    );
    let icon_cy = if ext.is_empty() {
        rect.center().y
    } else {
        rect.center().y - 8.0
    };
    mi::paint_centered(
        ui.painter(),
        pos2(rect.center().x, icon_cy),
        icon,
        30.0,
        cat_col,
    );
    if !ext.is_empty() {
        paint_ext_badge(ui, rect, ext, cat_col, p);
    }
}

fn paint_ext_badge(ui: &mut egui::Ui, rect: Rect, ext: &str, cat_col: Color32, p: &Palette) {
    let label = ext.to_ascii_uppercase();
    let label = if label.len() > 5 {
        label[..5].to_string()
    } else {
        label
    };
    let font = FontId::new(9.5, crate::ui::tokens::typography::semibold_family());
    let tw = ui
        .painter()
        .layout_no_wrap(label.clone(), font.clone(), cat_col)
        .size()
        .x;
    let bw = (tw + 10.0).min(rect.width() - 10.0);
    let badge = Rect::from_center_size(pos2(rect.center().x, rect.max.y - 13.0), vec2(bw, 15.0));
    ui.painter().rect_filled(
        badge,
        CornerRadius::same(4),
        mk::blend(p.bg_card, cat_col, 0.18),
    );
    ui.painter().text(
        badge.center(),
        Align2::CENTER_CENTER,
        label,
        font,
        cat_col,
    );
}

fn load_entry(path: &str, ext: &str, exists: bool) -> Entry {
    if exists && is_image_ext(ext) {
        if let Some(img) = load_image_thumb(path) {
            return Entry::ImageThumb(img);
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(img) = load_windows_icon(path, ext, exists) {
            return Entry::ShellIcon(img);
        }
    }
    Entry::None
}

fn load_image_thumb(path: &str) -> Option<ColorImage> {
    let img = image::open(path).ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let side = w.min(h);
    let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let resized = cropped
        .resize_exact(THUMB_PX, THUMB_PX, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let mut raw = resized.into_raw();
    apply_rounded_alpha_mask(&mut raw, THUMB_PX, THUMB_PX, 12.0);
    Some(ColorImage::from_rgba_unmultiplied(
        [THUMB_PX as usize, THUMB_PX as usize],
        &raw,
    ))
}

/// Anti-aliased rounded-rectangle alpha mask so image thumbnails have crisp
/// rounded corners regardless of backend texture clipping.
fn apply_rounded_alpha_mask(rgba: &mut [u8], w: u32, h: u32, radius: f32) {
    let half_w = w as f32 * 0.5;
    let half_h = h as f32 * 0.5;
    let r = radius.min(half_w).min(half_h);
    let inner_x = half_w - r;
    let inner_y = half_h - r;

    for y in 0..h {
        let py = y as f32 + 0.5 - half_h;
        for x in 0..w {
            let px = x as f32 + 0.5 - half_w;
            let qx = px.abs() - inner_x;
            let qy = py.abs() - inner_y;
            let dist = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt()
                + qx.max(qy).min(0.0)
                - r;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            let idx = ((y * w + x) * 4 + 3) as usize;
            rgba[idx] = ((rgba[idx] as f32) * cov).round() as u8;
        }
    }
}

#[cfg(target_os = "windows")]
fn load_windows_icon(path: &str, ext: &str, exists: bool) -> Option<ColorImage> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    #[repr(C)]
    struct ShFileInfoW {
        h_icon: *mut c_void,
        i_icon: i32,
        dw_attributes: u32,
        sz_display_name: [u16; 260],
        sz_type_name: [u16; 80],
    }

    #[repr(C)]
    struct IconInfo {
        f_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        hbm_mask: *mut c_void,
        hbm_color: *mut c_void,
    }

    #[repr(C)]
    struct Bitmap {
        bm_type: i32,
        bm_width: i32,
        bm_height: i32,
        bm_width_bytes: i32,
        bm_planes: u16,
        bm_bits_pixel: u16,
        bm_bits: *mut c_void,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHGetFileInfoW(
            psz_path: *const u16,
            dw_file_attributes: u32,
            psfi: *mut ShFileInfoW,
            cb_file_info: u32,
            u_flags: u32,
        ) -> usize;
    }

    #[link(name = "user32")]
    extern "system" {
        fn PrivateExtractIconsW(
            sz_file_name: *const u16,
            n_icon_index: i32,
            cx_icon: i32,
            cy_icon: i32,
            phicon: *mut *mut c_void,
            piconid: *mut u32,
            n_icons: u32,
            flags: u32,
        ) -> u32;
        fn GetIconInfo(h_icon: *mut c_void, piconinfo: *mut IconInfo) -> i32;
        fn DestroyIcon(h_icon: *mut c_void) -> i32;
        fn GetDC(hwnd: *mut c_void) -> *mut c_void;
        fn ReleaseDC(hwnd: *mut c_void, hdc: *mut c_void) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn GetObjectW(h: *mut c_void, c: i32, pv: *mut c_void) -> i32;
        fn GetDIBits(
            hdc: *mut c_void,
            hbm: *mut c_void,
            start: u32,
            c_lines: u32,
            lpv_bits: *mut c_void,
            lpbmi: *mut BitmapInfoHeader,
            usage: u32,
        ) -> i32;
        fn DeleteObject(ho: *mut c_void) -> i32;
    }

    const SHGFI_ICON: u32 = 0x0000_0100;
    const SHGFI_LARGEICON: u32 = 0x0000_0000;
    const SHGFI_USEFILEATTRIBUTES: u32 = 0x0000_0010;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;

    let mut h_icon: *mut c_void = std::ptr::null_mut();

    if exists {
        let wide: Vec<u16> = std::ffi::OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        if matches!(ext, "exe" | "ico" | "dll" | "scr") {
            let mut icon_id: u32 = 0;
            let count = unsafe {
                PrivateExtractIconsW(wide.as_ptr(), 0, 64, 64, &mut h_icon, &mut icon_id, 1, 0)
            };
            if count == 0 {
                h_icon = std::ptr::null_mut();
            }
        }

        if h_icon.is_null() {
            let mut sfi: ShFileInfoW = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                SHGetFileInfoW(
                    wide.as_ptr(),
                    0,
                    &mut sfi,
                    std::mem::size_of::<ShFileInfoW>() as u32,
                    SHGFI_ICON | SHGFI_LARGEICON,
                )
            };
            if ok != 0 {
                h_icon = sfi.h_icon;
            }
        }
    } else if !ext.is_empty() {
        let dummy = format!("file.{ext}");
        let wide: Vec<u16> = std::ffi::OsStr::new(&dummy)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut sfi: ShFileInfoW = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            SHGetFileInfoW(
                wide.as_ptr(),
                FILE_ATTRIBUTE_NORMAL,
                &mut sfi,
                std::mem::size_of::<ShFileInfoW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
            )
        };
        if ok != 0 {
            h_icon = sfi.h_icon;
        }
    }

    if h_icon.is_null() {
        return None;
    }

    let mut ii: IconInfo = unsafe { std::mem::zeroed() };
    let got_info = unsafe { GetIconInfo(h_icon, &mut ii) } != 0;
    unsafe { DestroyIcon(h_icon) };
    if !got_info {
        return None;
    }

    let result = (|| -> Option<ColorImage> {
        if ii.hbm_color.is_null() {
            return None;
        }
        let mut bmp: Bitmap = unsafe { std::mem::zeroed() };
        if unsafe {
            GetObjectW(
                ii.hbm_color,
                std::mem::size_of::<Bitmap>() as i32,
                &mut bmp as *mut Bitmap as *mut c_void,
            )
        } == 0
        {
            return None;
        }
        let w = bmp.bm_width;
        let h = bmp.bm_height;
        if w <= 0 || h <= 0 || w > 512 || h > 512 {
            return None;
        }

        let mut bmi = BitmapInfoHeader {
            bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
            bi_width: w,
            bi_height: -h, // top-down
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0, // BI_RGB
            bi_size_image: 0,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        };

        let px_count = (w * h) as usize;
        let mut bgra = vec![0u8; px_count * 4];
        let hdc = unsafe { GetDC(std::ptr::null_mut()) };
        if hdc.is_null() {
            return None;
        }
        let lines = unsafe {
            GetDIBits(
                hdc,
                ii.hbm_color,
                0,
                h as u32,
                bgra.as_mut_ptr() as *mut c_void,
                &mut bmi,
                0,
            )
        };
        if lines == 0 {
            unsafe { ReleaseDC(std::ptr::null_mut(), hdc) };
            return None;
        }

        let has_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);
        if !has_alpha && !ii.hbm_mask.is_null() {
            let mut mask = vec![0u8; px_count * 4];
            let mlines = unsafe {
                GetDIBits(
                    hdc,
                    ii.hbm_mask,
                    0,
                    h as u32,
                    mask.as_mut_ptr() as *mut c_void,
                    &mut bmi,
                    0,
                )
            };
            if mlines != 0 {
                for (px, m) in bgra.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                    px[3] = if m[0] == 0 { 255 } else { 0 };
                }
            }
        }
        unsafe { ReleaseDC(std::ptr::null_mut(), hdc) };

        // BGRA -> RGBA
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        Some(ColorImage::from_rgba_unmultiplied(
            [w as usize, h as usize],
            &bgra,
        ))
    })();

    unsafe {
        if !ii.hbm_color.is_null() {
            DeleteObject(ii.hbm_color);
        }
        if !ii.hbm_mask.is_null() {
            DeleteObject(ii.hbm_mask);
        }
    }

    result
}
