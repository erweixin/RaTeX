//! Glyph outlines as SVG `<path>` via `ab_glyph` (feature `standalone`).

use std::cell::OnceCell;
use std::collections::HashMap;
use std::fmt::Write;
use std::rc::Rc;

use ab_glyph::{Font, FontRef, FontVec, OutlineCurve};
use ratex_font::FontId;
use ratex_font_loader::{OutlineSourceId, ParsedFontSet, SystemFontResolver};

pub(crate) enum SvgFont<'a> {
    Parsed(&'a FontVec),
    Raw(Box<LazyRawFont<'a>>),
    System(&'a FontRef<'static>),
}

pub(crate) struct LazyRawFont<'a> {
    bytes: &'a [u8],
    face_index: u32,
    parsed: OnceCell<Result<FontRef<'a>, ab_glyph::InvalidFont>>,
}

impl<'a> LazyRawFont<'a> {
    fn get(&self) -> Option<&FontRef<'a>> {
        self.parsed
            .get_or_init(|| FontRef::try_from_slice_and_index(self.bytes, self.face_index))
            .as_ref()
            .ok()
    }
}

impl SvgFont<'_> {
    fn glyph_id(&self, ch: char) -> ab_glyph::GlyphId {
        match self {
            Self::Parsed(font) => font.glyph_id(ch),
            Self::Raw(raw) => raw
                .get()
                .map_or(ab_glyph::GlyphId(0), |font| font.glyph_id(ch)),
            Self::System(font) => font.glyph_id(ch),
        }
    }

    fn units_per_em(&self) -> Option<f32> {
        match self {
            Self::Parsed(font) => font.units_per_em(),
            Self::Raw(raw) => raw.get().and_then(Font::units_per_em),
            Self::System(font) => font.units_per_em(),
        }
    }

    fn h_advance_unscaled(&self, glyph_id: ab_glyph::GlyphId) -> f32 {
        match self {
            Self::Parsed(font) => font.h_advance_unscaled(glyph_id),
            Self::Raw(raw) => raw
                .get()
                .map_or(0.0, |font| font.h_advance_unscaled(glyph_id)),
            Self::System(font) => font.h_advance_unscaled(glyph_id),
        }
    }

    fn cached_outline(
        &self,
        font_id: FontId,
        source_id: OutlineSourceId,
        glyph_id: ab_glyph::GlyphId,
    ) -> Option<std::sync::Arc<[OutlineCurve]>> {
        match self {
            Self::Parsed(font) => ratex_font_loader::outline_cache::get_or_compute_outline_fontvec(
                font_id, font, source_id, glyph_id,
            ),
            Self::Raw(raw) => raw.get().and_then(|font| {
                ratex_font_loader::outline_cache::get_or_compute_outline_with_source_id(
                    font_id, font, source_id, glyph_id,
                )
            }),
            Self::System(font) => {
                ratex_font_loader::outline_cache::get_or_compute_outline_with_source_id(
                    font_id, font, source_id, glyph_id,
                )
            }
        }
    }
}

pub(crate) struct SvgFontRef<'a> {
    font: SvgFont<'a>,
    source_id: OutlineSourceId,
}

/// Build a map combining cached small `FontVec`s with borrowed raw large fonts.
pub(crate) fn build_font_refs(data: &ParsedFontSet) -> HashMap<FontId, SvgFontRef<'_>> {
    let mut refs = HashMap::new();
    for (id, font, source_id) in data.iter_with_source() {
        refs.insert(
            *id,
            SvgFontRef {
                font: SvgFont::Parsed(font),
                source_id,
            },
        );
    }
    for (id, bytes, source_id) in data.iter_raw_with_source() {
        refs.insert(
            *id,
            SvgFontRef {
                font: SvgFont::Raw(Box::new(LazyRawFont {
                    bytes,
                    face_index: ratex_font_loader::font_face_index(*id),
                    parsed: OnceCell::new(),
                })),
                source_id,
            },
        );
    }
    refs
}

/// Vector path or color-emoji raster (`sbix` PNG as `data:image/png`), matching `ratex-render::render_glyph`.
#[derive(Debug)]
pub(crate) enum StandaloneGlyph {
    Path(GlyphPath),
    Image {
        href: String,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
}

/// Same geometry as `ratex-render`: SVG user space, y downward. Emoji uses bitmap **before** outline
/// so COLR/sbix faces do not paint invisible vector masks.
pub(crate) fn standalone_glyph(
    px: f32,
    py: f32,
    glyph_em: f32,
    font_name: &str,
    char_code: u32,
    font_cache: &HashMap<FontId, SvgFontRef<'_>>,
    system_fonts: &SystemFontResolver,
) -> Option<StandaloneGlyph> {
    let font_id = FontId::parse(font_name).unwrap_or(FontId::MainRegular);
    let font_entry = match font_cache.get(&font_id) {
        Some(entry) => entry,
        None => font_cache.get(&FontId::MainRegular)?,
    };
    let font = &font_entry.font;

    let ch = ratex_font::katex_ttf_glyph_char(font_id, char_code);
    let glyph_id = font.glyph_id(ch);

    if glyph_id.0 == 0 {
        return try_system_unicode_fallback_svg(
            px,
            py,
            glyph_em,
            ch,
            font_cache,
            system_fonts,
            false,
        );
    }

    if font_id == FontId::EmojiFallback {
        return try_emoji_raster_or_vector_svg(
            px,
            py,
            glyph_em,
            ch,
            font_entry.source_id,
            font,
            glyph_id,
        );
    }

    if font_id == FontId::CjkRegular {
        if let Some(d) = resolve_outline(
            px,
            py,
            glyph_em,
            FontId::CjkRegular,
            font_entry.source_id,
            font,
            glyph_id,
        ) {
            return Some(StandaloneGlyph::Path(d));
        }
        if let Some(g) =
            try_emoji_raster_then_vector_svg(px, py, glyph_em, ch, font_cache, system_fonts)
        {
            return Some(g);
        }
        return outline_char_with_system_fallback(
            px,
            py,
            glyph_em,
            ch,
            FontId::CjkFallback,
            font_cache,
            system_fonts,
        );
    }

    if font_id == FontId::CjkFallback {
        if let Some(d) = resolve_outline(
            px,
            py,
            glyph_em,
            FontId::CjkFallback,
            font_entry.source_id,
            font,
            glyph_id,
        ) {
            return Some(StandaloneGlyph::Path(d));
        }
        return try_emoji_raster_then_vector_svg(px, py, glyph_em, ch, font_cache, system_fonts);
    }

    if let Some(d) = resolve_outline(
        px,
        py,
        glyph_em,
        font_id,
        font_entry.source_id,
        font,
        glyph_id,
    ) {
        return Some(StandaloneGlyph::Path(d));
    }

    let skip_main = font_id == FontId::MainRegular;
    try_system_unicode_fallback_svg(px, py, glyph_em, ch, font_cache, system_fonts, skip_main)
}

fn outline_char_with_entry(
    px: f32,
    py: f32,
    em: f32,
    ch: char,
    font_id: FontId,
    entry: &SvgFontRef<'_>,
) -> Option<StandaloneGlyph> {
    let glyph_id = entry.font.glyph_id(ch);
    if glyph_id.0 == 0 {
        return None;
    }
    resolve_outline(px, py, em, font_id, entry.source_id, &entry.font, glyph_id)
        .map(StandaloneGlyph::Path)
}

fn outline_char_with_system_fallback(
    px: f32,
    py: f32,
    em: f32,
    ch: char,
    font_id: FontId,
    font_cache: &HashMap<FontId, SvgFontRef<'_>>,
    system_fonts: &SystemFontResolver,
) -> Option<StandaloneGlyph> {
    if let Some(entry) = font_cache.get(&font_id) {
        return outline_char_with_entry(px, py, em, ch, font_id, entry);
    }

    let resolved = system_fonts.get(font_id).ok().flatten()?;
    let entry = SvgFontRef {
        font: SvgFont::System(resolved.font()),
        source_id: resolved.source_id(),
    };
    outline_char_with_entry(px, py, em, ch, font_id, &entry)
}

fn try_emoji_png_data_url(px: f32, py: f32, em: f32, ch: char) -> Option<StandaloneGlyph> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    if !ratex_unicode_font::is_emoji_candidate(ch) {
        return None;
    }

    #[cfg(target_os = "macos")]
    let request_em = em * 2.0;
    #[cfg(not(target_os = "macos"))]
    let request_em = em;

    let strike = ratex_unicode_font::emoji_png_raster_for_char(ch, request_em)?;
    let ppm = f32::from(strike.pixels_per_em.max(1));
    let mut scale = em / ppm;
    // Scale emoji to fit 1.0em layout width if it's wider (prevents overflow).
    let actual_width_em = f32::from(strike.width) / ppm;
    let assumed_width = 1.0;
    if actual_width_em > 0.01 && actual_width_em > assumed_width * 1.01 {
        scale *= assumed_width / actual_width_em;
    }
    let x = px + f32::from(strike.x) * scale;
    // Match `ratex-render::try_blit_raster_glyph`: `y` is the bitmap bottom in y-up strike space;
    // then nudge so the strike's vertical center aligns with the math axis (mixed `\text` + math).
    let mut y = py - (f32::from(strike.y) + f32::from(strike.height)) * scale;
    let center_strike = (f32::from(strike.y) + f32::from(strike.height) / 2.0) / ppm;
    let axis = ratex_font::get_global_metrics(0).axis_height as f32;
    y += (center_strike - axis) * em;
    let w = f32::from(strike.width) * scale;
    let h = f32::from(strike.height) * scale;
    let href = format!("data:image/png;base64,{}", STANDARD.encode(&strike.data));
    Some(StandaloneGlyph::Image { href, x, y, w, h })
}

fn try_emoji_raster_then_vector_svg(
    px: f32,
    py: f32,
    em: f32,
    ch: char,
    font_cache: &HashMap<FontId, SvgFontRef<'_>>,
    system_fonts: &SystemFontResolver,
) -> Option<StandaloneGlyph> {
    if !ratex_unicode_font::is_emoji_candidate(ch) {
        return None;
    }
    if let Some(img) = try_emoji_png_data_url(px, py, em, ch) {
        return Some(img);
    }
    outline_char_with_system_fallback(
        px,
        py,
        em,
        ch,
        FontId::EmojiFallback,
        font_cache,
        system_fonts,
    )
}
fn try_emoji_raster_or_vector_svg(
    px: f32,
    py: f32,
    em: f32,
    ch: char,
    source_id: OutlineSourceId,
    font: &SvgFont<'_>,
    glyph_id: ab_glyph::GlyphId,
) -> Option<StandaloneGlyph> {
    if let Some(img) = try_emoji_png_data_url(px, py, em, ch) {
        return Some(img);
    }
    resolve_outline(px, py, em, FontId::EmojiFallback, source_id, font, glyph_id)
        .map(StandaloneGlyph::Path)
}
fn try_system_unicode_fallback_svg(
    px: f32,
    py: f32,
    em: f32,
    ch: char,
    font_cache: &HashMap<FontId, SvgFontRef<'_>>,
    system_fonts: &SystemFontResolver,
    skip_main_regular: bool,
) -> Option<StandaloneGlyph> {
    if !skip_main_regular {
        if let Some(fallback) = font_cache.get(&FontId::MainRegular) {
            let fid = fallback.font.glyph_id(ch);
            if fid.0 != 0 {
                if let Some(d) = resolve_outline(
                    px,
                    py,
                    em,
                    FontId::MainRegular,
                    fallback.source_id,
                    &fallback.font,
                    fid,
                ) {
                    return Some(StandaloneGlyph::Path(d));
                }
            }
        }
    }
    if let Some(glyph) = outline_char_with_system_fallback(
        px,
        py,
        em,
        ch,
        FontId::CjkRegular,
        font_cache,
        system_fonts,
    ) {
        return Some(glyph);
    }
    if let Some(g) = try_emoji_raster_then_vector_svg(px, py, em, ch, font_cache, system_fonts) {
        return Some(g);
    }
    outline_char_with_system_fallback(
        px,
        py,
        em,
        ch,
        FontId::CjkFallback,
        font_cache,
        system_fonts,
    )
}

#[derive(Debug)]
pub(crate) struct GlyphPath {
    key: (FontId, OutlineSourceId, ab_glyph::GlyphId),
    curves: std::sync::Arc<[OutlineCurve]>,
    x: f32,
    y: f32,
    scale: f32,
    definition: Option<Rc<str>>,
}

/// Assign shared glyph IDs and emit their definitions in display-list order.
pub(crate) fn prepare_glyph_definitions(glyphs: &mut [Option<StandaloneGlyph>]) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};

    const SIMPLE_OUTLINE_MAX_CURVES: usize = 9;
    const SIMPLE_OUTLINE_MIN_USES: usize = 10;

    let mut out = String::new();
    let mut seen = HashMap::new();
    let mut next_id = 0usize;
    for glyph in glyphs.iter().flatten() {
        let StandaloneGlyph::Path(path) = glyph else {
            continue;
        };
        let (count, id) = seen.entry(path.key).or_insert((0, None));
        *count += 1;
        // For dashes and brackets, a definition plus two href attributes per
        // use can outweigh the savings. Amortize these over more occurrences.
        let min_uses = if path.curves.len() <= SIMPLE_OUTLINE_MAX_CURVES {
            SIMPLE_OUTLINE_MIN_USES
        } else {
            2
        };
        if *count != min_uses {
            continue;
        }
        if next_id == 0 {
            out.push_str("<defs>");
        }
        let mut d = String::with_capacity(256);
        write_outline(&mut d, &path.curves, 0.0, 0.0, 1.0);
        // The ordinal keeps IDs unique within this SVG even if two paths hash alike.
        let mut hash = DefaultHasher::new();
        d.hash(&mut hash);
        let name = format!("g{:x}-{next_id}", hash.finish());
        let _ = write!(
            out,
            r#"<path id="{name}" d="{d}" fill-rule="nonzero" stroke="none"/>"#
        );
        *id = Some(Rc::from(name));
        next_id += 1;
    }
    if next_id != 0 {
        out.push_str("</defs>");
        for glyph in glyphs.iter_mut().flatten() {
            if let StandaloneGlyph::Path(path) = glyph {
                path.definition = seen[&path.key].1.clone();
            }
        }
    }
    out
}

impl GlyphPath {
    pub(crate) fn write_start(&self, out: &mut String) {
        if let Some(id) = &self.definition {
            // Round-trip the f32 scale, which can be much smaller than one.
            let _ = write!(
                out,
                r##"<use href="#{id}" xlink:href="#{id}" transform="translate({} {}) scale({})""##,
                self.x, self.y, self.scale
            );
        } else {
            out.push_str(r#"<path d=""#);
            write_outline(out, &self.curves, self.x, self.y, self.scale);
            out.push_str(r#"" fill-rule="nonzero" stroke="none""#);
        }
    }
}

fn resolve_outline(
    px: f32,
    py: f32,
    em: f32,
    font_id: FontId,
    source_id: OutlineSourceId,
    font: &SvgFont<'_>,
    glyph_id: ab_glyph::GlyphId,
) -> Option<GlyphPath> {
    let curves = font.cached_outline(font_id, source_id, glyph_id)?;
    if curves.is_empty() {
        return None;
    }
    let units_per_em = font.units_per_em().unwrap_or(1000.0);
    let mut scale = em / units_per_em;

    // Emoji outline fallback has no KaTeX metrics; scale it to the 1.0em width that layout
    // allocates for missing emoji so Windows vector fallback does not overflow.
    if font_id == FontId::EmojiFallback {
        let actual_advance = font.h_advance_unscaled(glyph_id);
        let actual_advance_em = actual_advance / units_per_em;
        let assumed_width = 1.0;
        if actual_advance_em > 0.01 && actual_advance_em > assumed_width * 1.01 {
            scale *= assumed_width / actual_advance_em;
        }
    }

    Some(GlyphPath {
        key: (font_id, source_id, glyph_id),
        curves,
        x: px,
        y: py,
        scale,
        definition: None,
    })
}

fn write_outline(out: &mut String, curves: &[OutlineCurve], px: f32, py: f32, scale: f32) {
    let point = |out: &mut String, p: ab_glyph::Point| {
        for n in [px + p.x * scale, py - p.y * scale] {
            // Most coordinates in unscaled TrueType outlines are integers.
            if n.fract() == 0.0 && n.abs() <= i16::MAX as f32 {
                let _ = write!(out, "{}", n as i16);
            } else {
                crate::fmt_num_to(out, n as f64);
            }
            out.push(' ');
        }
    };
    let mut last_end = None;
    for curve in curves {
        let (start, end) = match *curve {
            OutlineCurve::Line(a, b)
            | OutlineCurve::Quad(a, _, b)
            | OutlineCurve::Cubic(a, _, _, b) => (a, b),
        };
        // Compare contour endpoints in font units, before placement or scaling.
        if last_end != Some(start) {
            if last_end.is_some() {
                out.push_str("Z ");
            }
            out.push('M');
            point(out, start);
        }
        match *curve {
            OutlineCurve::Line(..) => out.push('L'),
            OutlineCurve::Quad(_, control, _) => {
                out.push('Q');
                point(out, control);
            }
            OutlineCurve::Cubic(_, a, b, _) => {
                out.push('C');
                point(out, a);
                point(out, b);
            }
        }
        point(out, end);
        last_end = Some(end);
    }
    if last_end.is_some() {
        out.push('Z');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ab_glyph::point;

    #[test]
    fn close_contours_remain_separate_at_small_scales() {
        let curves = [
            OutlineCurve::Line(point(0.0, 0.0), point(10.0, 0.0)),
            OutlineCurve::Line(point(10.0, 0.0), point(0.0, 0.0)),
            OutlineCurve::Line(point(1.0, 0.0), point(1.0, 10.0)),
        ];
        // One font unit becomes less than 0.01 user units at small sizes.
        for scale in [1.0, 0.005] {
            let mut d = String::new();
            write_outline(&mut d, &curves, 0.0, 0.0, scale);
            assert_eq!(d.matches('M').count(), 2, "{d}");
            assert_eq!(d.matches('Z').count(), 2, "{d}");
        }
    }
}
