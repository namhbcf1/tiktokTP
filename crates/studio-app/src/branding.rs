//! tiktokTP brand logo (TP mark), embedded so a bare exe and the dev workspace
//! use the same artwork for the control center, window icons and exe icon.

use crate::win_preview::OfficialBrandIcon;
use std::path::PathBuf;
use std::sync::OnceLock;

/// 256x256 PNG shown in the GPUI control center header.
pub const BRAND_PNG: &[u8] = include_bytes!("../../../assets/branding/tp-logo-256.png");

/// Multi-size ICO embedded in the executable resource by build.rs.
const BRAND_ICO: &[u8] = include_bytes!("../../../assets/branding/tp-logo.ico");

fn materialize_ico() -> Option<PathBuf> {
    let dir = std::env::temp_dir().join("tiktokTP");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("tp-logo.ico");
    let up_to_date = std::fs::metadata(&path)
        .map(|meta| meta.len() == BRAND_ICO.len() as u64)
        .unwrap_or(false);
    if !up_to_date {
        std::fs::write(&path, BRAND_ICO).ok()?;
    }
    Some(path)
}

/// Brand icon decoded once for the egui viewport icon and Win32 window icons.
pub fn load_brand_icon() -> Option<OfficialBrandIcon> {
    static ICON: OnceLock<Option<OfficialBrandIcon>> = OnceLock::new();
    ICON.get_or_init(|| {
        let rgba = image::load_from_memory(BRAND_PNG).ok()?.to_rgba8();
        let (width, height) = (rgba.width(), rgba.height());
        if width == 0 || height == 0 {
            return None;
        }
        let ico_path = materialize_ico()?;
        Some(OfficialBrandIcon {
            ico_path,
            rgba: rgba.into_raw(),
            width,
            height,
        })
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_brand_logo_decodes_to_a_square_rgba_icon() {
        let icon = load_brand_icon().expect("embedded brand logo must decode");
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
        assert!(icon.ico_path.is_file());
        assert_eq!(
            std::fs::metadata(&icon.ico_path).unwrap().len(),
            BRAND_ICO.len() as u64
        );
    }
}
