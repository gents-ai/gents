use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Clear, Paragraph, Widget, Wrap};

use super::{
    draw_footer, draw_no_matches, draw_rows, form, list, sessions, setup, sidebar, theme,
    titled_block, Pick,
};
use crate::app::input::LineInput;
use crate::app::layers::{Layer, LayerKind};
use crate::app::App;
use crate::jump;
use crate::keys::KeySet;
use crate::layout::{keys_rows_area, titled_area};
use crate::sample::{key_rows, note, MenuId, SidebarRow, Tone, PICKER_FOOTER};

const KEYS_FOOTNOTE: &str = "Sample bindings to react to. Switch sets from the jump bar.";
const KEYS_FOOTNOTE_WORD: &str = "Sample bindings to react to. Switch sets from the jump bar. \
    While writing, ctrl-w deletes a word.";
const PROMPT_W: u16 = 3;
const JUMP_FOOTER: &str = " enter jump · ctrl-n/ctrl-p move · esc back";

/// The rows of a menu, the picker or the jump bar: under the title, above the footer, and under
/// the picker's and the jump bar's prompt.
pub fn list_area(kind: LayerKind, rect: Rect) -> Rect {
    let area = titled_area(rect);
    let (top, bottom) = match kind {
        LayerKind::Picker => (2, 3),
        LayerKind::Jump => (2, 2),
        _ => (0, 3),
    };
    Rect {
        y: area.y + top,
        height: area.height.saturating_sub(top + bottom),
        ..area
    }
}

/// Everything under the top layer, lower layers too, dims to faint text.
pub fn draw(app: &App, area: Rect, buf: &mut Buffer) -> Option<String> {
    let mut drawn_prompt = None;
    for (depth, layer) in app.layers.iter().enumerate() {
        let focused = depth + 1 == app.layers.len();
        if focused {
            buf.set_style(buf.area, Style::new().fg(theme::FAINT));
        }
        let rect = app.layer_rect(layer, area, depth as u16, focused);
        Clear.render(rect, buf);
        buf.set_style(rect, Style::new().fg(theme::DEFAULT).bg(theme::BG));
        match layer.kind {
            LayerKind::Jump => draw_jump(app, layer, rect, focused, buf),
            LayerKind::Picker => draw_picker(app, layer, rect, focused, buf),
            LayerKind::Menu(id) => draw_menu(app, layer, id, rect, focused, buf),
            LayerKind::Keys => draw_keys(app, layer, rect, focused, buf),
            LayerKind::Sessions => sessions::draw(app, rect, focused, buf),
            LayerKind::Sidebar => {
                let prompt = sidebar::draw(app, rect, focused, buf);
                if focused {
                    drawn_prompt = prompt;
                }
            }
            LayerKind::Setup => setup::draw(app, rect, focused, buf),
            LayerKind::Form => form::draw(app, rect, focused, buf),
        }
    }
    drawn_prompt
}

fn draw_menu(app: &App, layer: &Layer, id: MenuId, rect: Rect, focused: bool, buf: &mut Buffer) {
    let area = titled_block(buf, rect, app.menu_title(id), focused);
    let (rows, footer) = app.menu_rows(id);
    let list = list_area(layer.kind, rect);
    draw_rows(buf, list, &rows, Some(layer.selected), Pick::Chosen);
    draw_footer(app, area, area.bottom() - 3, footer, buf);
}

fn draw_prompt(area: Rect, prompt: &str, filter: &LineInput, buf: &mut Buffer) {
    buf.set_string(area.x, area.y, prompt, theme::tone(Tone::Label));
    let room = area.width - PROMPT_W;
    let (query, _) = filter.view(room);
    buf.set_stringn(
        area.x + PROMPT_W,
        area.y,
        query,
        usize::from(room),
        theme::tone(Tone::Plain),
    );
}

pub fn cursor(filter: &LineInput, rect: Rect) -> Position {
    let area = titled_area(rect);
    let (_, column) = filter.view(area.width - PROMPT_W);
    Position::new(area.x + PROMPT_W + column, area.y)
}

fn draw_picker(app: &App, layer: &Layer, rect: Rect, focused: bool, buf: &mut Buffer) {
    let area = titled_block(buf, rect, "New session · pick an agent", focused);
    draw_prompt(area, " > ", &layer.filter, buf);

    let list = list_area(layer.kind, rect);
    let rows: Vec<SidebarRow> = app
        .picker_matches(layer.filter.text())
        .into_iter()
        .map(|agent| SidebarRow {
            text: agent.text.clone().into(),
            ..note("", agent.tone)
        })
        .collect();
    if rows.is_empty() {
        draw_no_matches(list, buf);
    } else {
        draw_rows(buf, list, &rows, Some(layer.selected), Pick::Chosen);
    }
    draw_footer(app, area, area.bottom() - 3, PICKER_FOOTER, buf);
}

fn draw_jump(app: &App, layer: &Layer, rect: Rect, focused: bool, buf: &mut Buffer) {
    let title = match layer.only {
        Some(jump::Group::Sessions) => "Switch session",
        _ => "Jump to",
    };
    let area = titled_block(buf, rect, title, focused);
    draw_prompt(area, " : ", &layer.filter, buf);
    if focused {
        draw_footer(app, area, area.bottom() - 2, JUMP_FOOTER, buf);
    }

    let list = list_area(layer.kind, rect);
    let rows = jump_rows(app, layer.only, layer.filter.text());
    if rows.is_empty() {
        draw_no_matches(list, buf);
        return;
    }
    let selected = rows.iter().position(|row| row.2 == Some(layer.selected));
    let rows: Vec<SidebarRow> = rows
        .into_iter()
        .map(|(text, tone, _)| SidebarRow {
            text: text.into(),
            ..note("", tone)
        })
        .collect();
    draw_rows(buf, list, &rows, selected, Pick::Chosen);
}

/// The jump bar's rows for `query`: each group's header, then its items, which carry their
/// position in `jump::items`.
pub(crate) fn jump_rows(
    app: &App,
    only: Option<jump::Group>,
    query: &str,
) -> Vec<(String, Tone, Option<usize>)> {
    let items = jump::items(app, only, query);
    let mut rows = Vec::new();
    for (index, item) in items.iter().enumerate() {
        if index == 0 || items[index - 1].group != item.group {
            rows.push((format!(" {}", item.group.header()), Tone::Label, None));
        }
        let text = format!(" {:<38}{}", item.label, item.meta);
        rows.push((text, Tone::Plain, Some(index)));
    }
    rows
}

fn key_row(name: &str, keys: &str) -> String {
    format!("{name:<28}{keys}")
}

/// The key set's rows as the Keys overlay lists them.
pub(crate) fn key_texts(set: KeySet) -> Vec<String> {
    let rows = key_rows(set).iter();
    rows.map(|&(name, keys)| key_row(name, keys)).collect()
}

/// Only the key set in use, so its people read their keys and no one else's.
fn draw_keys(app: &App, layer: &Layer, rect: Rect, focused: bool, buf: &mut Buffer) {
    titled_block(buf, rect, "Keys", focused);
    let rows = keys_rows_area(rect);
    let set = app.keymap.set();
    let width = usize::from(rows.width);

    let header = key_row("", set.name());
    buf.set_stringn(rows.x, rows.y - 1, header, width, theme::tone(Tone::Label));

    let lines = list::lines(&key_texts(set), rows.width);
    let first = layer
        .selected
        .min(lines.len().saturating_sub(usize::from(rows.height)));
    for (line, y) in lines[first..].iter().zip(rows.top()..rows.bottom()) {
        buf.set_stringn(rows.x, y, &line.text, width, theme::tone(Tone::Plain));
    }

    let footnote = Rect::new(rows.x, rows.bottom(), rows.width, 2);
    let text = match set {
        KeySet::Emacs => KEYS_FOOTNOTE,
        KeySet::Regular | KeySet::Vim => KEYS_FOOTNOTE_WORD,
    };
    Paragraph::new(text)
        .style(theme::tone(Tone::Label))
        .wrap(Wrap { trim: true })
        .render(footnote, buf);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::KeySet::{Regular, Vim};
    use crate::sample::MenuId;
    use crate::source::Agent;
    use crate::testing::{find, press, screen, shows_words, with_sample_session};

    fn long_agent(text: String) -> Agent {
        Agent {
            id: "Long".to_string(),
            name: "Long".to_string(),
            text,
            tone: Tone::Plain,
            model: None,
            account: None,
            role: None,
            ready: crate::source::Readiness::Ready,
        }
    }

    /// Each row selected in turn shows all of its words.
    fn check_rows(app: &mut App, rows: &[String], what: &str) {
        for (index, row) in rows.iter().enumerate() {
            app.layers.last_mut().expect("a layer").selected = index;
            assert!(shows_words(&screen(app), row), "{what} row {index}: {row}");
        }
    }

    #[test]
    fn menus_and_the_picker_show_every_word_at_phone_widths() {
        use MenuId::*;
        let menus = [
            Accounts,
            Agents,
            Tools,
            Tasks,
            Status,
            NodeSettings,
            AppSettings,
            Workflows,
            Skills,
            Triggers,
            Schedules,
            EventSources,
            RemoteTools,
            AllowedFolders,
            UxPlugins,
            Packs,
            Profiles,
            Usage,
            Nodes,
            Sharing,
            General,
            KeySets,
            Themes,
            Developer,
            Experimental,
        ];
        let picker_row = " Engineer     default       ChatGPT subscription";
        for (w, h) in [(40, 16), (45, 21)] {
            let mut app = with_sample_session(App::new(Regular, w, h));
            let text = format!("{picker_row} with a much longer row to fit");
            app.agents.push(long_agent(text));
            for id in menus {
                app.layers.clear();
                app.push_layer(LayerKind::Menu(id));
                let rows: Vec<String> = app
                    .menu_rows(id)
                    .0
                    .iter()
                    .map(|row| row.text.to_string())
                    .collect();
                check_rows(&mut app, &rows, &format!("{id:?} at {w}x{h}"));
            }
            app.layers.clear();
            app.push_layer(LayerKind::Picker);
            let rows: Vec<String> = app.agents.iter().map(|agent| agent.text.clone()).collect();
            check_rows(&mut app, &rows, &format!("picker at {w}x{h}"));
        }
    }

    #[test]
    fn a_popup_grows_to_its_longest_row() {
        let mut app = with_sample_session(App::new(Regular, 200, 40));
        let text = format!(" Long{:>85}", "Claude subscription");
        assert_eq!(text.len(), 90);
        app.agents.push(long_agent(text.clone()));
        app.push_layer(LayerKind::Picker);
        assert!(app.top_layer_rect().expect("the picker").width >= 92);
        assert!(find(&screen(&app), &text).is_some());
    }

    #[test]
    fn the_jump_list_wraps_at_phone_width() {
        let mut app = with_sample_session(App::new(Regular, 40, 16));
        app.push_layer(LayerKind::Jump);
        let items = jump::items(&app, None, "");
        let rows: Vec<String> = items
            .iter()
            .map(|item| format!(" {:<38}{}", item.label, item.meta))
            .collect();
        check_rows(&mut app, &rows, "jump at 40x16");
    }

    #[test]
    fn the_keys_overlay_scrolls_to_its_last_line() {
        let mut app = App::new(Regular, 40, 16);
        press(&mut app, "?");
        for _ in 0..100 {
            press(&mut app, "down");
        }
        let &(name, keys) = key_rows(Regular).last().expect("a key row");
        assert!(shows_words(&screen(&app), &key_row(name, keys)));
    }

    #[test]
    fn a_deep_stack_draws_at_the_smallest_window() {
        let mut app = App::new(Vim, 60, 16);
        for _ in 0..40 {
            app.push_layer(LayerKind::Jump);
            app.push_layer(LayerKind::Menu(MenuId::Accounts));
        }
        app.push_layer(LayerKind::Keys);
        assert_eq!(app.layers.len(), 42);
        let s = screen(&app);
        assert!(s[s.len() - 2].contains("sample data"));
    }
}
