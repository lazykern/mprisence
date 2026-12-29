use std::borrow::Cow;

use unicode_bidi::{BidiInfo, Level};

/// Reorder mixed RTL/LTR display text into visual order using UAX #9.
/// Pure LTR strings are returned borrowed without allocating.
///
/// NOTE: `epaint` / `harfrust` 0.38 already shapes each RTL run right-to-left
/// internally, so if we reverse the characters within an RTL run here it gets
/// reversed a second time. Reorder only the *run positions* (keeping each run's
/// logical character order intact) so mixed RTL+LTR lines appear in visual order.
pub fn reorder_for_display(text: &str) -> Cow<'_, str> {
    if text.is_ascii() || !contains_bidi_sensitive(text) {
        return Cow::Borrowed(text);
    }
    let bidi = BidiInfo::new(text, Some(Level::ltr()));
    if !bidi.has_rtl() {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for (idx, para) in bidi.paragraphs.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let line = para.range.clone();
        let (levels, runs) = bidi.visual_runs(para, line);
        for run in runs {
            let chunk = text[run.clone()].trim_end_matches('\n');
            if levels[run.start].is_rtl() {
                // `unicode-bidi`'s `visual_runs` groups the entire RTL embedding
                // (e.g. "שלום / مرحبا") as one contiguous run. Split into script
                // sub-runs and reverse their order, keeping each word's chars in
                // logical order so `harfrust` shapes Arabic/Hebrew RTL properly.
                let mut sub_runs = split_rtl_subruns(chunk);
                sub_runs.reverse();
                for sub in sub_runs {
                    out.push_str(sub);
                }
            } else {
                out.push_str(chunk);
            }
        }
    }
    Cow::Owned(out)
}

fn is_rtl_char(c: char) -> bool {
    matches!(
        c as u32,
        0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF
    )
}

fn split_rtl_subruns(chunk: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut cur_rtl: Option<bool> = None;
    for (idx, ch) in chunk.char_indices() {
        let rtl = is_rtl_char(ch);
        match cur_rtl {
            None => cur_rtl = Some(rtl),
            Some(prev) if prev != rtl => {
                parts.push(&chunk[start..idx]);
                start = idx;
                cur_rtl = Some(rtl);
            }
            Some(_) => {}
        }
    }
    if start < chunk.len() {
        parts.push(&chunk[start..]);
    }
    parts
}

fn contains_bidi_sensitive(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c as u32,
            0x0590..=0x08FF
                | 0x200F
                | 0x202A..=0x202E
                | 0x2066..=0x2069
                | 0xFB1D..=0xFDFF
                | 0xFE70..=0xFEFF
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_ltr_and_thai_untouched() {
        assert!(matches!(
            reorder_for_display("Hello world"),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            reorder_for_display("ถ้าเราเจอกันอีก (Until Then)"),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            reorder_for_display("夜に駆ける"),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn reorders_mixed_rtl_and_ltr_runs_without_reversing_chars() {
        let input = "Track: שלום / مرحبا (v2)";
        let visual = reorder_for_display(input);
        assert_ne!(visual.as_ref(), input);
        let arabic_pos = visual.find('م').unwrap();
        let hebrew_pos = visual.find('ש').unwrap();
        assert!(
            arabic_pos < hebrew_pos,
            "expected Arabic run before Hebrew in visual LTR order, got: {visual:?}"
        );
        // Logical order inside each RTL run must remain intact for harfrust shaping.
        assert!(visual.contains("שלום"), "Hebrew word reversed: {visual:?}");
        assert!(visual.contains("مرحبا"), "Arabic word reversed: {visual:?}");
    }
}
