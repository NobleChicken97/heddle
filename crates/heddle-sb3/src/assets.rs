//! Generated placeholder assets.
//!
//! An `.sb3` with no costumes can load but renders nothing, and some tooling rejects it.
//! Heddle therefore always ships at least one tiny valid SVG per target until real asset
//! import lands.

use crate::model::Costume;

/// A 2x2 blue square, as SVG.
pub const DEFAULT_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2" viewBox="0 0 2 2"><rect width="2" height="2" fill="#4c97ff"/></svg>"##;

/// Builds a costume backed by the default SVG, plus the bytes to embed.
#[must_use]
pub fn default_costume(name: &str) -> (Costume, Vec<u8>) {
    let bytes = DEFAULT_SVG.as_bytes().to_vec();
    let digest = crate::asset_stem(&bytes);
    let costume = Costume {
        asset_id: digest.clone(),
        name: name.to_owned(),
        md5ext: format!("{digest}.svg"),
        data_format: "svg".to_owned(),
        rotation_center_x: 1.0,
        rotation_center_y: 1.0,
        bitmap_resolution: None,
    };
    (costume, bytes)
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_SVG, default_costume};

    #[test]
    fn costume_name_matches_its_bytes() {
        let (costume, bytes) = default_costume("backdrop1");
        assert_eq!(bytes, DEFAULT_SVG.as_bytes());
        assert_eq!(costume.asset_id, crate::asset_stem(&bytes));
        assert_eq!(costume.md5ext, format!("{}.svg", costume.asset_id));
        assert_eq!(costume.data_format, "svg");
    }
}
