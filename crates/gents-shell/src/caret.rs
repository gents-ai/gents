use crate::app::App;
use crate::draw::theme::{self, Theme, Token};

/// DECSCUSR and OSC 112: the user's own cursor shape and colour, written on the way out.
pub(crate) const RESTORE: &str = "\x1b[0 q\x1b]112\x07";

/// The terminal's own cursor, which input methods and screen readers follow, as a bar in brand
/// green (the design's colour for interaction) that the terminal blinks while motion is on, so
/// nothing redraws on a timer. Written only when the theme or motion changes.
#[derive(Default)]
pub(crate) struct Caret {
    shown: Option<(Theme, bool)>,
}

impl Caret {
    pub(crate) fn changes(&mut self, app: &App) -> String {
        let wanted = (app.theme, app.motion);
        if self.shown == Some(wanted) {
            return String::new();
        }
        self.shown = Some(wanted);
        let shape = if app.motion { 5 } else { 6 };
        let color = theme::hex(Token::Brand, app.theme);
        format!("\x1b[{shape} q\x1b]12;#{color:06x}\x07")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::KeySet::Regular;

    #[test]
    fn a_blinking_brand_bar_is_written_once_and_again_when_theme_or_motion_change() {
        let mut app = App::new(Regular, 80, 24);
        let mut caret = Caret::default();
        assert_eq!(caret.changes(&app), "\x1b[5 q\x1b]12;#cdffcb\x07");
        assert_eq!(caret.changes(&app), "");
        app.motion = false;
        assert_eq!(caret.changes(&app), "\x1b[6 q\x1b]12;#cdffcb\x07");
        app.theme = Theme::Light;
        assert_eq!(caret.changes(&app), "\x1b[6 q\x1b]12;#283f2d\x07");
    }
}
