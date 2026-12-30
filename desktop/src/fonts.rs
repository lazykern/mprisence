use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;

use egui::{Context, FontData, FontDefinitions, FontFamily};

pub const SEMIBOLD_FAMILY: &str = "semibold";

pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let mut loaded_primary = false;

    if let Some(bytes) = load_system_font("sans-serif:weight=regular") {
        fonts.font_data.insert(
            "system-sans-regular".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "system-sans-regular".to_owned());
        loaded_primary = true;
    }

    let mut semibold_stack = Vec::new();
    if let Some(bytes) = load_system_font("sans-serif:weight=semibold") {
        fonts.font_data.insert(
            "system-sans-semibold".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        semibold_stack.push("system-sans-semibold".to_owned());
    } else if let Some(bytes) = load_system_font("sans-serif:weight=bold") {
        fonts.font_data.insert(
            "system-sans-semibold".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        semibold_stack.push("system-sans-semibold".to_owned());
    }
    if loaded_primary {
        semibold_stack.push("system-sans-regular".to_owned());
    }
    if !semibold_stack.is_empty() {
        fonts
            .families
            .insert(FontFamily::Name(SEMIBOLD_FAMILY.into()), semibold_stack);
    }

    let mut loaded_mono = false;
    if let Some(bytes) = load_system_font("monospace:weight=regular") {
        fonts.font_data.insert(
            "system-mono-regular".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "system-mono-regular".to_owned());
        loaded_mono = true;
    }

    // Remove bundled fallback fonts from the active stacks when system fonts were found,
    // so bundled fonts are only used when nothing is found.
    if loaded_primary {
        let kept = strip_bundled_fallbacks(&fonts.font_data, "system-");
        if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
            list.retain(|name| name.starts_with("system-"));
        }
        if let Some(list) = fonts
            .families
            .get_mut(&FontFamily::Name(SEMIBOLD_FAMILY.into()))
        {
            list.retain(|name| name.starts_with("system-"));
        }
        if loaded_mono {
            if let Some(list) = fonts.families.get_mut(&FontFamily::Monospace) {
                list.retain(|name| name.starts_with("system-"));
            }
            fonts.font_data = kept;
        }
    }

    ctx.set_fonts(fonts);
}

fn strip_bundled_fallbacks(
    data: &BTreeMap<String, Arc<FontData>>,
    prefix: &str,
) -> BTreeMap<String, Arc<FontData>> {
    data.iter()
        .filter(|(k, _)| k.starts_with(prefix))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn load_system_font(pattern: &str) -> Option<Vec<u8>> {
    let output = Command::new("fc-match")
        .args(["-f", "%{file}", pattern])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8(output.stdout).ok()?;
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Avoid pulling multi-megabyte TTC collections as the primary font;
    // SystemFontProvider memory-maps CJK/emoji fallbacks on demand.
    let meta = std::fs::metadata(trimmed).ok()?;
    if meta.len() > 4 * 1024 * 1024 {
        return None;
    }
    std::fs::read(trimmed).ok()
}
