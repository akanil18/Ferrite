//! Bundled fonts: Host Grotesk (UI) and DM Mono (paths, code, keys).
//!
//! Both are licensed under the SIL Open Font License; the license texts live
//! next to the font files in `assets/fonts/`.
//!
//! Host Grotesk ships as a single variable font, so the regular and bold
//! faces are the same file instantiated at different `wght` coordinates.

use std::sync::Arc;

use egui::epaint::text::VariationCoords;
use egui::{FontData, FontDefinitions, FontFamily, FontTweak};

static HOST_GROTESK: &[u8] = include_bytes!("../../../assets/fonts/HostGrotesk-Variable.ttf");
static DM_MONO_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/DMMono-Regular.ttf");
static DM_MONO_MEDIUM: &[u8] = include_bytes!("../../../assets/fonts/DMMono-Medium.ttf");

/// Font-data key and family name for Host Grotesk, regular weight.
pub const UI_REGULAR: &str = "HostGrotesk-Regular";
/// Font-data key and family name for Host Grotesk, bold weight.
pub const UI_BOLD: &str = "HostGrotesk-Bold";
/// Font-data key for DM Mono, regular weight.
pub const MONO_REGULAR: &str = "DMMono-Regular";
/// Font-data key and family name for DM Mono, medium weight.
pub const MONO_MEDIUM: &str = "DMMono-Medium";

const WEIGHT_REGULAR: f32 = 400.0;
const WEIGHT_BOLD: f32 = 700.0;

fn host_grotesk(weight: f32) -> FontData {
    FontData::from_static(HOST_GROTESK).tweak(FontTweak {
        coords: VariationCoords::new([(b"wght", weight)]),
        ..Default::default()
    })
}

/// Font definitions with Ferrite's fonts first and egui's defaults as fallback
/// (for symbols and emoji the bundled fonts do not cover).
pub fn definitions() -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let fallback_prop = defs.families[&FontFamily::Proportional].clone();
    let fallback_mono = defs.families[&FontFamily::Monospace].clone();

    let data = [
        (UI_REGULAR, host_grotesk(WEIGHT_REGULAR)),
        (UI_BOLD, host_grotesk(WEIGHT_BOLD)),
        (MONO_REGULAR, FontData::from_static(DM_MONO_REGULAR)),
        (MONO_MEDIUM, FontData::from_static(DM_MONO_MEDIUM)),
    ];
    for (name, font) in data {
        defs.font_data.insert(name.to_owned(), Arc::new(font));
    }

    let with_fallback = |primary: &str, fallback: &[String]| {
        std::iter::once(primary.to_owned())
            .chain(fallback.iter().cloned())
            .collect::<Vec<_>>()
    };
    defs.families.insert(
        FontFamily::Proportional,
        with_fallback(UI_REGULAR, &fallback_prop),
    );
    defs.families.insert(
        FontFamily::Name(UI_BOLD.into()),
        with_fallback(UI_BOLD, &fallback_prop),
    );
    defs.families.insert(
        FontFamily::Monospace,
        with_fallback(MONO_REGULAR, &fallback_mono),
    );
    defs.families.insert(
        FontFamily::Name(MONO_MEDIUM.into()),
        with_fallback(MONO_MEDIUM, &fallback_mono),
    );
    defs
}

/// Installs Ferrite's fonts on the context.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(definitions());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_grotesk_supports_both_weights() {
        let axes = FontData::from_static(HOST_GROTESK).variation_axes();
        let wght = axes
            .iter()
            .find(|a| a.tag.to_be_bytes() == *b"wght")
            .expect("Host Grotesk should be a variable font with a wght axis");
        assert!(wght.range.contains(WEIGHT_REGULAR));
        assert!(wght.range.contains(WEIGHT_BOLD));
    }

    #[test]
    fn every_family_starts_with_a_bundled_font() {
        let defs = definitions();
        for family in [
            FontFamily::Proportional,
            FontFamily::Monospace,
            FontFamily::Name(UI_BOLD.into()),
            FontFamily::Name(MONO_MEDIUM.into()),
        ] {
            let first = &defs.families[&family][0];
            assert!(defs.font_data.contains_key(first), "{family:?} -> {first}");
            assert!(!defs.font_data[first].font.is_empty());
        }
    }
}
