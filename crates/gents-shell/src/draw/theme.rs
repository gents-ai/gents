use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier, Style};

use crate::app::markdown::Look;
use crate::sample::Tone;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

impl Theme {
    pub fn name(self) -> &'static str {
        match self {
            Theme::Dark => "dark",
            Theme::Light => "light",
        }
    }
}

/// Drawing uses `Color::Indexed(token)` as a placeholder; `resolve` replaces it with the theme's
/// colour at the end of `draw`, so the discriminants are the indexes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Bg,
    Panel,
    Field,
    Code,
    InlineCode,
    Heading,
    Default,
    Secondary,
    Subtle,
    Faint,
    Brand,
    Warn,
    Add,
    Del,
    AddBg,
    DelBg,
    Marker,
    MarkerInk,
    Link,
}

pub const TOKENS: [Token; 19] = [
    Token::Bg,
    Token::Panel,
    Token::Field,
    Token::Code,
    Token::InlineCode,
    Token::Heading,
    Token::Default,
    Token::Secondary,
    Token::Subtle,
    Token::Faint,
    Token::Brand,
    Token::Warn,
    Token::Add,
    Token::Del,
    Token::AddBg,
    Token::DelBg,
    Token::Marker,
    Token::MarkerInk,
    Token::Link,
];

const fn token(token: Token) -> Color {
    Color::Indexed(token as u8)
}

pub const BG: Color = token(Token::Bg);
pub const PANEL: Color = token(Token::Panel);
pub const FIELD: Color = token(Token::Field);
pub const CODE: Color = token(Token::Code);
pub const INLINE_CODE: Color = token(Token::InlineCode);
pub const HEADING: Color = token(Token::Heading);
pub const DEFAULT: Color = token(Token::Default);
pub const SECONDARY: Color = token(Token::Secondary);
pub const SUBTLE: Color = token(Token::Subtle);
pub const FAINT: Color = token(Token::Faint);
pub const BRAND: Color = token(Token::Brand);
pub const WARN: Color = token(Token::Warn);
pub const ADD: Color = token(Token::Add);
pub const DEL: Color = token(Token::Del);
pub const ADD_BG: Color = token(Token::AddBg);
pub const DEL_BG: Color = token(Token::DelBg);
pub const MARKER: Color = token(Token::Marker);
pub const MARKER_INK: Color = token(Token::MarkerInk);
pub const LINK: Color = token(Token::Link);

const fn rgb(token: Token) -> (u32, u32) {
    match token {
        Token::Bg => (0x1e1e1e, 0xffffff),
        Token::Panel => (0x252525, 0xf5f5f5),
        Token::Field => (0x2d2d2d, 0xebebeb),
        Token::Code => (0x262626, 0xf2f2f2),
        Token::InlineCode => (0x2d2d2d, 0xebebeb),
        Token::Heading => (0xcccccc, 0x283f2d),
        Token::Default => (0xcccccc, 0x333333),
        Token::Secondary => (0x999999, 0x5c5c5c),
        Token::Subtle => (0x666666, 0xa3a3a3),
        Token::Faint => (0x666666, 0xa3a3a3),
        Token::Brand => (0xcdffcb, 0x283f2d),
        Token::Warn => (0xe5bd62, 0x9a6200),
        Token::Add => (0xc3f2c1, 0x47664e),
        Token::Del => (0xf2998b, 0xa63d2f),
        Token::AddBg => (0x14301f, 0xdcf5e3),
        Token::DelBg => (0x3a1d19, 0xfbe3e0),
        Token::Marker => (0xf3f4a9, 0xf3f4a9),
        Token::MarkerInk => (0x0b110c, 0x0b110c),
        Token::Link => (0x8ab4f8, 0x1a5fb4),
    }
}

/// `token`'s colour in `theme`, as `0xRRGGBB`.
pub fn hex(token: Token, theme: Theme) -> u32 {
    let (dark, light) = rgb(token);
    if theme == Theme::Dark {
        dark
    } else {
        light
    }
}

fn paint(color: Color, theme: Theme) -> Color {
    match color {
        Color::Indexed(index) => match TOKENS.get(usize::from(index)) {
            Some(&token) => Color::from_u32(hex(token, theme)),
            None => color,
        },
        _ => color,
    }
}

pub fn resolve(buf: &mut Buffer, theme: Theme) {
    for cell in &mut buf.content {
        cell.fg = paint(cell.fg, theme);
        cell.bg = paint(cell.bg, theme);
    }
}

pub const SELECTED: Style = Style::new()
    .fg(HEADING)
    .bg(FIELD)
    .add_modifier(Modifier::BOLD);

pub fn tone(tone: Tone) -> Style {
    let color = match tone {
        Tone::Plain => DEFAULT,
        Tone::Heading => return Style::new().fg(HEADING).add_modifier(Modifier::BOLD),
        Tone::Secondary => SECONDARY,
        Tone::Accent => BRAND,
        Tone::Label => SUBTLE,
        Tone::Warn => WARN,
        Tone::Add => ADD,
        Tone::Del => DEL,
        Tone::You => DEFAULT,
        Tone::Reply => DEFAULT,
        Tone::Faint => FAINT,
        Tone::Code => DEFAULT,
        Tone::File(_) => DEFAULT,
        Tone::Link => LINK,
    };
    Style::new().fg(color)
}

/// A row's styled span, over the row's own style.
pub(crate) fn look(look: Look) -> Style {
    let style = look.tone.map_or_else(Style::new, tone);
    let style = style.add_modifier(look.modifier);
    if look.code {
        style.bg(INLINE_CODE)
    } else {
        style
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    #[test]
    fn tokens_are_listed_in_order() {
        for (index, token) in TOKENS.iter().enumerate() {
            assert_eq!(*token as usize, index);
        }
    }

    #[test]
    fn resolve_paints_the_theme_and_leaves_other_colours() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 2, 1));
        buf[(0, 0)].set_fg(BRAND).set_bg(FIELD);
        buf[(1, 0)].set_fg(Color::Magenta);
        resolve(&mut buf, Theme::Light);
        assert_eq!(buf[(0, 0)].fg, Color::from_u32(0x283f2d));
        assert_eq!(buf[(0, 0)].bg, Color::from_u32(0xebebeb));
        assert_eq!(buf[(1, 0)].fg, Color::Magenta);
    }

    #[test]
    fn a_link_reads_on_every_ground_it_stands_on() {
        let luminance = |colour: Color| {
            let Color::Rgb(red, green, blue) = colour else {
                panic!("{colour:?} is not resolved");
            };
            let linear = |channel: u8| match f64::from(channel) / 255.0 {
                low if low <= 0.04045 => low / 12.92,
                high => ((high + 0.055) / 1.055).powf(2.4),
            };
            0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue)
        };
        let selected = SELECTED.bg.expect("the selected row's ground");
        for theme in [Theme::Dark, Theme::Light] {
            let link = paint(LINK, theme);
            // A text selection reverses a cell, which swaps the pair and keeps its ratio.
            for ground in [BG, PANEL, FIELD, CODE, INLINE_CODE, selected] {
                let ground = paint(ground, theme);
                let (one, other) = (luminance(link), luminance(ground));
                let ratio = (one.max(other) + 0.05) / (one.min(other) + 0.05);
                assert!(ratio >= 4.5, "{theme:?} on {ground:?}: {ratio:.2}");
            }
            for other in [DEFAULT, HEADING, BRAND, ADD, DEL] {
                assert_ne!(link, paint(other, theme), "{theme:?}");
            }
        }
    }
}
