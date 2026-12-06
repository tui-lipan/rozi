#[cfg(feature = "desktop-font-picker")]
/// Installed monospace families, as reported by the same font database used by the desktop host.
pub(crate) fn monospace_families() -> Vec<String> {
    let mut database = fontdb::Database::new();
    database.load_system_fonts();
    let mut families = database
        .faces()
        .filter(|face| face.monospaced)
        .filter(|face| {
            // Fixed-pitch metadata alone also admits emoji and symbol-only fonts.
            database.with_face_data(face.id, |bytes, index| {
                ttf_parser::Face::parse(bytes, index).is_ok_and(|font| {
                    ['A', 'a', '0']
                        .into_iter()
                        .all(|ch| font.glyph_index(ch).is_some())
                })
            }) == Some(true)
        })
        .filter_map(|face| face.families.first().map(|(name, _)| name.clone()))
        .collect::<Vec<_>>();
    families.sort_by_cached_key(|name| name.to_lowercase());
    families.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    families
}

#[cfg(not(feature = "desktop-font-picker"))]
pub(crate) fn monospace_families() -> Vec<String> {
    Vec::new()
}
