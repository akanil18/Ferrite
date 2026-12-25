//! Bundled fonts: Host Grotesk (UI) and DM Mono (paths, code, keys), plus a
//! subset of Noto Sans Math (operators, arrows, letterlike symbols) as a
//! fallback for math in Markdown previews.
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
static NOTO_MATH: &[u8] = include_bytes!("../../../assets/fonts/NotoSansMath-Subset.ttf");

/// Font-data key and family name for Host Grotesk, regular weight.
pub const UI_REGULAR: &str = "HostGrotesk-Regular";
/// Font-data key and family name for Host Grotesk, bold weight.
pub const UI_BOLD: &str = "HostGrotesk-Bold";
/// Font-data key for DM Mono, regular weight.
pub const MONO_REGULAR: &str = "DMMono-Regular";
/// Font-data key and family name for DM Mono, medium weight.
pub const MONO_MEDIUM: &str = "DMMono-Medium";
/// Font-data key for the Noto Sans Math subset (a fallback only).
pub const MATH: &str = "NotoSansMath";
/// egui's bundled monospace font; it draws `⁺ ⁻ ₌ ₍ ₎` the others lack.
const HACK: &str = "Hack";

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
    let mut fallback_prop = defs.families[&FontFamily::Proportional].clone();
    let mut fallback_mono = defs.families[&FontFamily::Monospace].clone();
    fallback_prop.extend([MATH.to_owned(), HACK.to_owned()]);
    fallback_mono.push(MATH.to_owned());

    let data = [
        (UI_REGULAR, host_grotesk(WEIGHT_REGULAR)),
        (UI_BOLD, host_grotesk(WEIGHT_BOLD)),
        (MONO_REGULAR, FontData::from_static(DM_MONO_REGULAR)),
        (MONO_MEDIUM, FontData::from_static(DM_MONO_MEDIUM)),
        (MATH, FontData::from_static(NOTO_MATH)),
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
    fn math_previews_have_every_glyph() {
        let ctx = egui::Context::default();
        install(&ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
        let samples = [
            r"\sum_{i=1}^{10} \frac{x^2+1}{2} \leq \infty",
            r"\forall x \in \mathbb{R}: \sqrt{x^2} = |x|, \alpha \to \beta \Rightarrow \gamma",
            r"\int_0^1 \nabla \cdot \vec{v} \, \partial t \neq \emptyset \cup \langle a \rangle",
            r"x_{(n+1)} \approx x_{n-1}^{-2} \pm \frac{1}{3} \times \Omega \mathcal{L}",
        ];
        for latex in samples {
            let text = ferrite_preview::math::to_unicode(latex);
            for family in [FontFamily::Proportional, FontFamily::Name(UI_BOLD.into())] {
                let font = egui::FontId::new(15.0, family.clone());
                let missing: String = text
                    .chars()
                    .filter(|c| !ctx.fonts_mut(|f| f.has_glyph(&font, *c)))
                    .collect();
                assert!(missing.is_empty(), "{family:?} lacks {missing:?} in {text}");
            }
        }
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
