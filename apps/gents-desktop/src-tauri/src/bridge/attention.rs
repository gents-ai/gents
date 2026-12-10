//! The menu bar icon, marked while something waits on the person. The main
//! view decides when (`hooks/menuBarMark.ts`, Lean `Attention.lit`).
use tauri::image::Image;
use tauri::{AppHandle, Runtime};

use super::TRAY_ID;

/// The menu bar icon's template image, plain or marked with a dot.
pub(super) fn icon_for(lit: bool) -> &'static [u8] {
    if lit {
        include_bytes!("../../icons/gents-app-icon-tray-dot@2x.png")
    } else {
        include_bytes!("../../icons/gents-app-icon-tray@2x.png")
    }
}

// Synchronous, so it runs on the main thread: the image and its template
// flag change in one pass of the run loop, never drawn in between.
#[tauri::command]
pub fn desktop_set_attention<R>(app: AppHandle<R>, lit: bool) -> Result<(), String>
where
    R: Runtime,
{
    let tray = app
        .tray_by_id(TRAY_ID)
        .ok_or("the menu bar icon is missing")?;
    let icon = Image::from_bytes(icon_for(lit)).map_err(|error| error.to_string())?;
    tray.set_icon(Some(icon))
        .map_err(|error| error.to_string())?;
    tray.set_icon_as_template(true)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marked_icon_is_the_plain_one_with_a_dot_added() {
        let plain = Image::from_bytes(icon_for(false)).unwrap();
        let marked = Image::from_bytes(icon_for(true)).unwrap();
        assert_eq!((plain.width(), plain.height()), (44, 44));
        assert_eq!((marked.width(), marked.height()), (44, 44));
        let pixels = |image: &Image<'_>| {
            image
                .rgba()
                .chunks(4)
                .map(|pixel| pixel.to_vec())
                .collect::<Vec<_>>()
        };
        let (plain, marked) = (pixels(&plain), pixels(&marked));
        let changed: Vec<usize> = (0..plain.len())
            .filter(|&index| plain[index] != marked[index])
            .collect();
        assert!(!changed.is_empty());
        for index in changed {
            /* the dot is drawn on clear pixels, in the glyph's black */
            assert_eq!(plain[index][3], 0, "pixel {index}");
            assert_eq!(&marked[index][..3], &[0, 0, 0], "pixel {index}");
            let (x, y) = (index % 44, index / 44);
            assert!(x >= 22 && y < 22, "pixel {index} is outside the top right");
        }
    }
}
