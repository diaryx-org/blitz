use kurbo::Affine;
use peniko::FontData;

pub(crate) const DEFAULT_TOLERANCE: f64 = 0.1;

pub(crate) enum LayerKind {
    Layer,
    Clip,
    /// A filter layer whose input and output are clipped to its filter region.
    FilterRegionLayer,
}

/// Whether a glyph run drawn with the given transforms can use Vello's glyph atlas cache.
///
/// Vello only supports caching glyphs that are drawn upright with a uniform scale. It checks
/// this itself when inserting a glyph into the atlas, but not when looking one up, so a skewed
/// (e.g. synthetic italic) or rotated run would otherwise be drawn using upright cached glyphs.
pub(crate) fn supports_glyph_caching(transform: Affine, glyph_transform: Option<Affine>) -> bool {
    let [a, b, c, d, _, _] = (transform * glyph_transform.unwrap_or_default()).as_coeffs();
    b == 0.0 && c == 0.0 && a == d && a > 0.0
}

/// PATCH(diaryx): whether `font` has bitmap glyphs, in an `sbix` (Apple Color Emoji), `CBDT` or
/// `EBDT` table.
///
/// vello_gpu can draw a bitmap glyph only from glifo's atlas, so a run in such a font is drawn
/// through it even when glyph caching is off, or under a transform
/// [`supports_glyph_caching`] refuses: glifo caches a bitmap at its strike's own size, under
/// any transform (`patches/glifo`), and draws it through the glyph's transform.
pub(crate) fn has_bitmap_glyphs(font: &FontData) -> bool {
    let Ok(font) = skrifa::FontRef::from_index(font.data.data(), font.index) else {
        return false;
    };
    [b"sbix", b"CBDT", b"EBDT"]
        .into_iter()
        .any(|tag| font.table_data(skrifa::Tag::new(tag)).is_some())
}
