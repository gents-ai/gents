//! The menu bar icon, marked while something waits on the person. The main
//! view counts what waits (`hooks/menuBarMark.ts`, Lean `Attention.count`);
//! the menu decides from that count (`tray::menu_model`).
use tauri::image::Image;
use tauri::tray::TrayIcon;
use tauri::Runtime;

/// The menu bar icon's template image, plain or marked with a dot.
pub(super) fn icon_for(lit: bool) -> &'static [u8] {
    if lit {
        include_bytes!("../../icons/gents-app-icon-tray-dot@2x.png")
    } else {
        include_bytes!("../../icons/gents-app-icon-tray@2x.png")
    }
}

// On the main thread only: the image and its template flag change in one
// pass of the run loop, never drawn in between.
pub(super) fn mark<R>(tray: &TrayIcon<R>, lit: bool) -> tauri::Result<()>
where
    R: Runtime,
{
    tray.set_icon(Some(Image::from_bytes(icon_for(lit))?))?;
    tray.set_icon_as_template(true)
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
