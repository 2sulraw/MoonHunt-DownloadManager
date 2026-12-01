//! RTL text seam for egui.
//!
//! epaint 0.37 *shapes* a run with `harfrust` (a HarfBuzz port): it picks the
//! joined forms, mirrors brackets and emits an RTL run's glyphs right to left.
//! What it has no notion of is bidi — runs are emitted in *logical* order — and
//! a sentence arrives as one run per word, because runs break wherever the font
//! changes and the stack resolves every space, digit, ASCII symbol and Latin
//! letter to Nunito while a Persian letter falls through to Vazirmatn. Handed
//! logical text, each word shapes perfectly and the words read left to right:
//! `هنوز دانلودی وجود ندارد` paints as `ندارد وجود دانلود هنوز`.
//!
//! So this module supplies the UAX #9 (Unicode Bidirectional Algorithm) pass
//! epaint lacks, one level above the shaper:
//! 1. Strip invisible bidi controls (Vazirmatn has no glyph for them).
//! 2. Resolve bidi levels (W1–W7, N0 paired brackets, N1–N2, I1–I2) with an
//!    RTL base paragraph direction, reorder into visual left-to-right order
//!    (L1–L2), and mirror odd-level brackets (L4).
//! 3. Compensate for `harfrust`: every contiguous Arabic-script run that
//!    contains RTL letters will be reversed by `harfrust` when epaint shapes it,
//!    so reverse those runs back to logical order in the output string. Nunito
//!    runs (Latin, digits, spaces, ASCII punctuation like `.` and `()`) are
//!    shaped LTR by epaint and stay in visual order.

/// Locales the old Vue app loaded as RTL (`src/i18n/index.ts`).
pub fn is_rtl(lang: &str) -> bool {
    matches!(lang, "fa" | "ar" | "he" | "ur")
}

/// True when `s` holds a character from an Arabic-script (cursive, right-to-left)
/// block — text that only shapes correctly when it is laid out as one run.
pub fn has_rtl(s: &str) -> bool {
    s.chars().any(|c| is_arabic_block(c as u32))
}

/// True when `s` holds an Arabic-script *letter* — the thing that decides which
/// way a word reads. The block also holds punctuation (`،` `؟`), which must not
/// drag a Latin word into RTL: `Chrome،` is still a Latin word.
fn has_rtl_letters(s: &str) -> bool {
    s.chars().any(|c| c.is_alphabetic() && is_arabic_block(c as u32))
}

fn is_arabic_block(c: u32) -> bool {
    matches!(
        c,
        0x0590..=0x05FF | 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF
            | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF
    )
}

/// Text as the painter should receive it: no bidi controls, units in display
/// order, letterforms left to the shaper.
pub fn visual(s: &str) -> String {
    let clean = strip_controls(s);
    if !has_rtl_letters(&clean) {
        return clean;
    }
    if !clean.contains('\n') {
        return visual_line(&clean);
    }
    clean
        .split('\n')
        .map(visual_line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Invisible format characters — no glyph in Vazirmatn, so they paint as tofu.
/// ZWNJ (U+200C) and ZWJ (U+200D) are *not* controls: they decide how letters
/// join and the shaper needs them.
fn strip_controls(s: &str) -> String {
    fn is_control(c: char) -> bool {
        matches!(c as u32, 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069)
    }
    if !s.chars().any(is_control) {
        return s.to_owned();
    }
    s.chars().filter(|c| !is_control(*c)).collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BidiClass {
    L,
    R,
    AL,
    EN,
    ES,
    ET,
    AN,
    CS,
    NSM,
    BN,
    WS,
    ON,
}

impl BidiClass {
    fn is_strong(self) -> bool {
        matches!(self, Self::L | Self::R | Self::AL)
    }

    fn is_neutral(self) -> bool {
        matches!(self, Self::ON | Self::WS | Self::BN)
    }

    /// Strong type for N0/N1/N2: EN and AN behave like R.
    fn neutral_strong(self) -> Option<Self> {
        match self {
            Self::L => Some(Self::L),
            Self::R | Self::AL | Self::EN | Self::AN => Some(Self::R),
            _ => None,
        }
    }
}

fn classify(c: char) -> BidiClass {
    let u = c as u32;
    match c {
        '\u{200C}' | '\u{200D}' | '\u{00AD}' => BidiClass::BN,
        '+' | '-' => BidiClass::ES,
        '#' | '$' | '%' | '°' | '±' | '‰' | '\u{066A}' => BidiClass::ET,
        ',' | '.' | ':' | '/' | '\u{00A0}' | '\u{060C}' | '\u{066B}' | '\u{066C}' => {
            BidiClass::CS
        }
        '0'..='9' | '²' | '³' | '¹' => BidiClass::EN,
        '\u{0660}'..='\u{0669}' | '\u{06F0}'..='\u{06F9}' => BidiClass::AN,
        _ if c.is_whitespace() => BidiClass::WS,
        _ if matches!(
            u,
            0x0610..=0x061A
                | 0x064B..=0x065F
                | 0x0670
                | 0x06D6..=0x06DC
                | 0x06DF..=0x06E4
                | 0x06E7..=0x06E8
                | 0x06EA..=0x06ED
                | 0x0300..=0x036F
        ) =>
        {
            BidiClass::NSM
        }
        _ if matches!(u, 0x0590..=0x05FF) && c.is_alphabetic() => BidiClass::R,
        _ if is_arabic_block(u) && (c.is_alphabetic() || u == 0x0640) => BidiClass::AL,
        _ if c.is_alphabetic() => BidiClass::L,
        _ => BidiClass::ON,
    }
}

fn paired_bracket_open(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        _ => None,
    }
}

fn is_paired_bracket_close(c: char) -> bool {
    matches!(c, ')' | ']' | '}')
}

fn bidi_mirror(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        _ => c,
    }
}

/// Characters that epaint resolves to Vazirmatn (not in Nunito) and shapes as
/// one RTL run when they contain RTL letters.
fn is_vazirmatn_char(c: char) -> bool {
    let u = c as u32;
    is_arabic_block(u) || matches!(u, 0x200C | 0x200D)
}

/// Reorder a single paragraph/line using UAX #9 (base direction = RTL, level 1)
/// and compensate for epaint's per-font run shaping.
fn visual_line(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    if n == 0 {
        return String::new();
    }

    let mut classes: Vec<BidiClass> = chars.iter().copied().map(classify).collect();
    let orig_ws: Vec<bool> = classes.iter().map(|&c| c == BidiClass::WS).collect();

    // W1: NSM takes the type of the preceding non-BN character (sor = R).
    let mut prev = BidiClass::R;
    for cls in &mut classes {
        if *cls == BidiClass::NSM {
            *cls = prev;
        } else if *cls != BidiClass::BN {
            prev = *cls;
        }
    }

    // W2: EN preceded by AL (nearest strong type) becomes AN.
    let mut last_strong = BidiClass::R;
    for cls in &mut classes {
        if cls.is_strong() {
            last_strong = *cls;
        } else if *cls == BidiClass::EN && last_strong == BidiClass::AL {
            *cls = BidiClass::AN;
        }
    }

    // W3: AL -> R.
    for cls in &mut classes {
        if *cls == BidiClass::AL {
            *cls = BidiClass::R;
        }
    }

    // W4: Single ES between EN and EN -> EN; single CS between EN/EN or AN/AN.
    for i in 1..n.saturating_sub(1) {
        if matches!(classes[i], BidiClass::ES | BidiClass::CS) {
            let left = (0..i).rev().find(|&j| classes[j] != BidiClass::BN).map(|j| classes[j]);
            let right = ((i + 1)..n).find(|&j| classes[j] != BidiClass::BN).map(|j| classes[j]);
            match (classes[i], left, right) {
                (BidiClass::ES, Some(BidiClass::EN), Some(BidiClass::EN)) => {
                    classes[i] = BidiClass::EN;
                }
                (BidiClass::ES, Some(BidiClass::AN), Some(BidiClass::AN)) => {
                    classes[i] = BidiClass::AN;
                }
                (BidiClass::CS, Some(BidiClass::EN), Some(BidiClass::EN)) => {
                    classes[i] = BidiClass::EN;
                }
                (BidiClass::CS, Some(BidiClass::AN), Some(BidiClass::AN)) => {
                    classes[i] = BidiClass::AN;
                }
                _ => {}
            }
        }
    }

    // W5: ET sequences adjacent to EN become EN.
    let mut i = 0;
    while i < n {
        if classes[i] == BidiClass::ET {
            let start = i;
            while i < n && matches!(classes[i], BidiClass::ET | BidiClass::BN) {
                i += 1;
            }
            let left_en = (0..start)
                .rev()
                .find(|&j| classes[j] != BidiClass::BN)
                .is_some_and(|j| classes[j] == BidiClass::EN);
            let right_en = (i..n)
                .find(|&j| classes[j] != BidiClass::BN)
                .is_some_and(|j| classes[j] == BidiClass::EN);
            if left_en || right_en {
                for cls in &mut classes[start..i] {
                    if *cls == BidiClass::ET {
                        *cls = BidiClass::EN;
                    }
                }
            }
        } else {
            i += 1;
        }
    }

    // W6: Remaining ES, ET, CS -> ON.
    for cls in &mut classes {
        if matches!(*cls, BidiClass::ES | BidiClass::ET | BidiClass::CS) {
            *cls = BidiClass::ON;
        }
    }

    // W7: EN preceded by L (nearest strong type, sor = R) becomes L.
    let mut last_strong = BidiClass::R;
    for cls in &mut classes {
        if matches!(*cls, BidiClass::L | BidiClass::R) {
            last_strong = *cls;
        } else if *cls == BidiClass::EN && last_strong == BidiClass::L {
            *cls = BidiClass::L;
        }
    }

    // N0: Paired bracket resolution (BPA) with embedding direction R.
    let mut stack: Vec<(usize, char)> = Vec::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (idx, &ch) in chars.iter().enumerate() {
        if classes[idx] != BidiClass::ON {
            continue;
        }
        if let Some(expected_close) = paired_bracket_open(ch) {
            if stack.len() < 63 {
                stack.push((idx, expected_close));
            } else {
                break;
            }
        } else if is_paired_bracket_close(ch) {
            if let Some(pos) = stack.iter().rposition(|&(_, exp)| exp == ch) {
                let (open_idx, _) = stack.remove(pos);
                stack.truncate(pos);
                pairs.push((open_idx, idx));
            }
        }
    }
    pairs.sort_by_key(|&(open_idx, _)| open_idx);

    for (open_idx, close_idx) in pairs {
        let mut has_r = false;
        let mut has_l = false;
        for &cls in &classes[(open_idx + 1)..close_idx] {
            match cls.neutral_strong() {
                Some(BidiClass::R) => {
                    has_r = true;
                    break;
                }
                Some(BidiClass::L) => has_l = true,
                _ => {}
            }
        }
        let resolved = if has_r {
            Some(BidiClass::R)
        } else if has_l {
            let before = (0..open_idx)
                .rev()
                .find_map(|j| classes[j].neutral_strong())
                .unwrap_or(BidiClass::R);
            Some(if before == BidiClass::L {
                BidiClass::L
            } else {
                BidiClass::R
            })
        } else {
            None
        };
        if let Some(dir) = resolved {
            classes[open_idx] = dir;
            classes[close_idx] = dir;
        }
    }

    // N1 & N2: Resolve neutral/BN runs between strong types (sor = eos = R).
    let mut i = 0;
    while i < n {
        if classes[i].is_neutral() {
            let start = i;
            while i < n && classes[i].is_neutral() {
                i += 1;
            }
            let prev_strong = (0..start)
                .rev()
                .find_map(|j| classes[j].neutral_strong())
                .unwrap_or(BidiClass::R);
            let next_strong = (i..n)
                .find_map(|j| classes[j].neutral_strong())
                .unwrap_or(BidiClass::R);
            let dir = if prev_strong == next_strong {
                prev_strong
            } else {
                BidiClass::R
            };
            for cls in &mut classes[start..i] {
                *cls = dir;
            }
        } else {
            i += 1;
        }
    }

    // I1 & I2: Assign levels (base level = 1).
    let mut levels: Vec<u8> = classes
        .iter()
        .map(|&cls| match cls {
            BidiClass::L | BidiClass::EN | BidiClass::AN => 2,
            _ => 1,
        })
        .collect();

    // L1: Trailing whitespace resets to base level 1.
    for j in (0..n).rev() {
        if orig_ws[j] {
            levels[j] = 1;
        } else {
            break;
        }
    }

    // L4 + L2: Build visual (left-to-right) sequence with mirroring on odd levels.
    let mut visual: Vec<(char, u8)> = chars
        .iter()
        .zip(levels.iter())
        .map(|(&ch, &lvl)| {
            let ch = if lvl % 2 == 1 { bidi_mirror(ch) } else { ch };
            (ch, lvl)
        })
        .collect();

    // Level 2 runs reversed, then entire level >= 1 line reversed.
    let mut i = 0;
    while i < n {
        if visual[i].1 >= 2 {
            let start = i;
            while i < n && visual[i].1 >= 2 {
                i += 1;
            }
            visual[start..i].reverse();
        } else {
            i += 1;
        }
    }
    visual.reverse();

    // Compensate for epaint/harfrust: a contiguous Vazirmatn run that holds RTL
    // letters is shaped RTL and reversed by harfrust, so emit it in logical
    // order (reverse it back) while keeping Nunito runs and neutral chars in
    // visual order.
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < visual.len() {
        if is_vazirmatn_char(visual[i].0) {
            let start = i;
            while i < visual.len() && is_vazirmatn_char(visual[i].0) {
                i += 1;
            }
            let has_letter = visual[start..i]
                .iter()
                .any(|&(c, _)| c.is_alphabetic() && is_arabic_block(c as u32));
            if has_letter {
                for &(c, _) in visual[start..i].iter().rev() {
                    out.push(c);
                }
            } else {
                for &(c, _) in &visual[start..i] {
                    out.push(c);
                }
            }
        } else {
            out.push(visual[i].0);
            i += 1;
        }
    }
    out
}

/// Shorten `text` until `fits` accepts it, marking the cut.
///
/// `text` is display order (see `visual`), so a Persian sentence's *end* sits at
/// the start of the string: that is the end CSS `text-overflow: ellipsis` clips
/// in an RTL layout. Latin text still loses its tail.
pub fn truncate(text: &str, fits: impl Fn(&str) -> bool) -> String {
    truncate_with(text, "\u{2026}", fits)
}

/// `truncate` with a caller-chosen ellipsis.
pub fn truncate_with(text: &str, ell: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(text) {
        return text.to_owned();
    }
    let rtl = has_rtl_letters(text);
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        if rtl {
            chars.remove(0);
        } else {
            chars.pop();
        }
        let rest: String = chars.iter().collect();
        let cand = if rtl {
            format!("{ell}{rest}")
        } else {
            format!("{rest}{ell}")
        };
        if fits(&cand) {
            return cand;
        }
    }
    ell.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtl_locales() {
        for lang in ["fa", "ar", "he", "ur"] {
            assert!(is_rtl(lang), "{lang}");
        }
        for lang in ["en", "fr", "ja", "zh", "ru", "es", "pt"] {
            assert!(!is_rtl(lang), "{lang}");
        }
    }

    #[test]
    fn units_are_ordered_for_the_painter() {
        // The painter emits runs in logical order (epaint has no bidi), so the
        // words have to arrive back to front. Letters stay logical.
        for (logical, painted) in [
            ("حداکثر سرعت دانلود کلی", "کلی دانلود سرعت حداکثر"),
            ("پورت 6802", "6802 پورت"),
            ("خاموش — کیفیت بالا", "بالا کیفیت — خاموش"),
            // A Latin phrase stays one unit; a Latin word next to Persian moves.
            ("افزونه Load unpacked", "Load unpacked افزونه"),
            ("مرورگر Chrome، Edge یا Brave", "Brave یا Chrome، Edge مرورگر"),
        ] {
            assert_eq!(visual(logical), painted, "{logical}");
        }
        // One word, or no RTL at all: nothing to order.
        for s in ["دانلود", "Download", "Load unpacked"] {
            assert_eq!(visual(s), s, "{s}");
        }
    }

    #[test]
    fn bidi_controls_are_not_painted() {
        assert_eq!(visual("\u{2067}سلام دنیا\u{2069}"), "دنیا سلام");
        // ZWNJ must survive: it keeps `ها` from joining the word.
        assert_eq!(visual("لینک\u{200C}ها"), "لینک\u{200C}ها");
    }

    #[test]
    fn truncate_cuts_the_sentence_end() {
        // Display order, so the sentence's end is at the start of the string.
        let vis = visual("دانلودهای فعال");
        let out = truncate(&vis, |s| s.chars().count() <= 8);
        assert!(out.starts_with('\u{2026}'), "{out}");
        let tail = &out['\u{2026}'.len_utf8()..];
        assert!(vis.ends_with(tail), "{out}");
        assert!(out.chars().count() <= 8, "{out}");
        // Latin text still loses its tail.
        let name = "a-long-filename.zip";
        let cut = truncate(name, |s| s.chars().count() <= 8);
        assert!(cut.ends_with('\u{2026}'), "{cut}");
        assert!(name.starts_with(&cut[..cut.len() - '\u{2026}'.len_utf8()]), "{cut}");
    }

    /// Characters that actually reach the screen, in left-to-right order.
    ///
    /// epaint appends zero-advance placeholder glyphs with no atlas allocation
    /// for cursor mapping (`emit_continuation_glyphs`), so those are filtered
    /// out — only glyphs with a real texture rect are painted.
    fn painted_chars(text: &str) -> Vec<char> {
        let ctx = egui::Context::default();
        crate::ui::theme::install_fonts(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear(); // epaint panics if a delta is dropped unapplied
        let font = egui::FontId::proportional(16.0);
        let galley =
            ctx.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), font, egui::Color32::WHITE));
        let mut glyphs: Vec<(f32, char)> = galley
            .rows
            .iter()
            .flat_map(|r| r.row.glyphs.iter())
            .filter(|g| g.uv_rect.size.x > 0.0)
            .map(|g| (g.pos.x, g.chr))
            .collect();
        glyphs.sort_by(|a, b| a.0.total_cmp(&b.0));
        glyphs.into_iter().map(|(_, c)| c).collect()
    }

    #[test]
    fn epaint_shapes_a_word_and_orders_its_glyphs() {
        // What epaint does get right: the shaper reverses an RTL run's glyphs,
        // so a single word needs nothing from us. If this fails, `harfrust` is
        // gone and the shaping has to come back here.
        assert_eq!(painted_chars("تنظیمات"), "تامیظنت".chars().collect::<Vec<_>>());
        assert_eq!(painted_chars("aria2"), "aria2".chars().collect::<Vec<_>>());
    }

    #[test]
    fn epaint_does_not_order_words() {
        // Why `visual()` reverses units at all: the space resolves to Nunito and
        // the letters to Vazirmatn, so each word is its own run and the runs
        // come out in logical order — the "words back to front" report. If
        // epaint ever grows bidi, this test is the one to delete.
        let painted: String = painted_chars("هنوز دانلود ندارد").into_iter().collect();
        assert_eq!(painted, "زونهدولناددرادن");
    }

    #[test]
    fn a_whole_sentence_paints_right_to_left() {
        let s = "هنوز دانلودی وجود ندارد";
        let painted: String = painted_chars(&visual(s)).into_iter().collect();
        // Painted left to right, a correct RTL sentence is its logical
        // characters in reverse (spaces have no ink).
        let want: String = s.chars().filter(|c| !c.is_whitespace()).rev().collect();
        assert_eq!(painted, want);
    }

    #[test]
    fn symbols_and_punctuation_stay_in_visual_position() {
        // Trailing period sits at the left end of the sentence.
        assert_eq!(visual("تنظیمات کلی برنامه."), ".برنامه کلی تنظیمات");
        let painted: String = painted_chars(&visual("تنظیمات کلی برنامه.")).into_iter().collect();
        assert_eq!(painted, ".همانربیلکتامیظنت");

        // Multiple sentences: each period sits at the left of its sentence.
        assert_eq!(
            visual("پروکسی غیرفعال است. آن را فعال کنید."),
            ".کنید فعال را آن .است غیرفعال پروکسی"
        );

        // Parentheses around Persian words: mirrored and placed outside.
        assert_eq!(
            visual("(موتور، مرحله، بایت‌ها، سلامت بک‌اند)"),
            "(بک‌اند سلامت بایت‌ها، مرحله، موتور،)"
        );
        assert_eq!(
            visual("(صرفه‌جویی ۳۰ تا ۵۰ مگابایت)."),
            ".(مگابایت ۵۰ تا ۳۰ صرفه‌جویی)"
        );

        // Parentheses around Latin words inside Persian.
        assert_eq!(visual("یوتیوب (yt-dlp)"), "(yt-dlp) یوتیوب");
        assert_eq!(visual("بستن (Esc)"), "(Esc) بستن");

        // Mixed Latin + Persian inside parentheses.
        assert_eq!(
            visual("(manifest.json + addon.js + راهنما)"),
            "(راهنما + manifest.json + addon.js)"
        );

        // Brackets / braces around Latin patterns.
        assert_eq!(
            visual("از الگوهایی مانند [1-100] و {mp4,webm} پشتیبانی می‌کند"),
            "می‌کند پشتیبانی {mp4,webm} و [1-100] مانند الگوهایی از"
        );

        // Guillemets around Persian phrase.
        assert_eq!(visual("با «نصب از پوشه» آزمایش کنید"), "کنید آزمایش «پوشه از نصب» با");
        let guillemet_painted: String = painted_chars(&visual("با «نصب»")).into_iter().collect();
        assert_eq!(guillemet_painted, "«بصن»اب");
    }

    #[test]
    fn latin_words_and_mixed_tokens_in_persian_sentences() {
        assert_eq!(
            visual("روی Load unpacked کلیک کرده و پوشه افزونه را انتخاب کنید."),
            ".کنید انتخاب را افزونه پوشه و کرده کلیک Load unpacked روی"
        );
        assert_eq!(
            visual("برای کاهش مصرف حافظه GPU غیرفعال کنید."),
            ".کنید غیرفعال GPU حافظه مصرف کاهش برای"
        );
        assert_eq!(
            visual("از قالب YYYY-MM-DD و HH:MM استفاده کنید"),
            "کنید استفاده HH:MM و YYYY-MM-DD قالب از"
        );
        // Mixed script in one token: `URL` is LTR on the right, `های` is RTL on its left.
        assert_eq!(visual("URLهای منبع"), "منبع هایURL");
        let painted: String = painted_chars(&visual("URLهای منبع")).into_iter().collect();
        assert_eq!(painted, "عبنمیاهURL");

        // Persian digits stay LTR inside each number.
        assert_eq!(visual("۱۰ تا ۲۰ مگابایت"), "مگابایت ۲۰ تا ۱۰");
        assert_eq!(visual("نسخه 1.2.3"), "1.2.3 نسخه");
    }
}
