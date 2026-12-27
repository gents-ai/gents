use super::sent::SEND_DEADLINE;
use super::strip::StripRow;
use super::transcript::{blank, own_item, sample_chat, wrap};
use super::*;
use crate::draw;
use crate::draw::theme;
use crate::keys::KeySet::{Emacs, Regular, Vim};
use crate::sample::{Opens, RunState, Running};
use crate::source::{Ending, SessionState};
use crate::testing::{
    buffer, click_text, find, keys, kinds, numbered, press, request_of, resolved, right_pane,
    screen, sent, session_row, shows_words, type_text, with_right_pane, with_sample_session,
};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Terminal;

fn alt(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT))
}

#[test]
fn ctrl_x_ctrl_c_quits_in_emacs() {
    let mut app = App::new(Emacs, 80, 24);
    press(&mut app, "ctrl-x");
    assert!(!app.should_quit());
    press(&mut app, "ctrl-c");
    assert!(app.should_quit());
}

#[test]
fn ctrl_x_ctrl_c_does_not_quit_in_vim() {
    let mut app = App::new(Vim, 80, 24);
    press(&mut app, "ctrl-x ctrl-c");
    assert!(!app.should_quit());
    assert_eq!(app.notice.as_deref(), Some("ctrl-c again to quit"));
}

#[test]
fn a_key_between_cancels_the_chord() {
    let mut app = App::new(Emacs, 80, 24);
    press(&mut app, "ctrl-x q ctrl-c");
    assert!(!app.should_quit());
}

#[test]
fn resize_updates_size() {
    let mut app = App::new(Vim, 132, 36);
    app.handle(Event::Resize(70, 24));
    assert_eq!(app.size, (70, 24));
}

#[test]
fn selections_start_on_a_selectable_row() {
    let app = with_sample_session(App::new(Vim, 80, 24));
    assert!(app.session_rows()[app.sessions_sel]
        .text
        .contains("cli ux redesign"));
    // The Background view has no selectable row.
    for (view, selected) in [View::Diff, View::Workflows].into_iter().zip(app.view_sel) {
        assert!(app.view_rows(view)[selected].selectable(), "{view:?}");
    }
}

#[test]
fn release_events_are_ignored() {
    let mut app = App::new(Emacs, 80, 24);
    let mut release = keys("ctrl-x")[0];
    release.kind = KeyEventKind::Release;
    app.handle(Event::Key(release));
    press(&mut app, "ctrl-c");
    assert!(!app.should_quit());
}

#[test]
fn empty_tab_starts_in_input_and_esc_i_round_trips() {
    let mut app = App::new(Vim, 132, 36);
    assert_eq!(app.mode, Mode::Input);
    press(&mut app, "esc");
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(app.ctx(), KeyCtx::Normal);
    press(&mut app, "i");
    assert_eq!(app.mode, Mode::Input);
    assert_eq!(app.ctx(), KeyCtx::Input);

    let mut app = App::new(Emacs, 132, 36);
    assert_eq!(app.ctx(), KeyCtx::Input);
    press(&mut app, "esc");
    assert_eq!(app.ctx(), KeyCtx::Input);
}

#[test]
fn enter_sends_and_appends_a_sample_reply() {
    for set in [Vim, Emacs] {
        let mut app = with_right_pane(App::new(set, 132, 36));
        app.tabs[0].welcome = false;
        type_text(&mut app, "hi");
        press(&mut app, "enter");
        let s = screen(&app);
        assert_eq!(find(&s, "hi "), Some((4, 92)));
        assert_eq!(find(&s, "Engineer"), Some((1, 48)));
        let reply = "sample reply: nothing is wired to an agent yet.";
        assert_eq!(find(&s, reply), Some((7, 31)));
        assert!(app.tabs[0].input.is_empty());
        assert!(buffer(&app)
            .content()
            .iter()
            .all(|c| c.bg != theme::HEADING));

        let tones: Vec<Tone> = app.tabs[0].lines.iter().map(|l| l.tone).collect();
        use Tone::{Plain, Reply, You};
        assert_eq!(tones, [You, Plain, Reply, Plain]);
    }
}

#[test]
fn enter_sends_a_draft_with_text_from_the_box_as_typed() {
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "   ");
    press(&mut app, "enter");
    assert!(app.tabs[0].lines.is_empty(), "whitespace only is not sent");
    assert_eq!(app.tabs[0].input.text(), "   ");

    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "hi");
    press(&mut app, "esc enter");
    assert!(app.tabs[0].lines.is_empty(), "not from normal mode");
    assert_eq!(app.tabs[0].input.text(), "hi");

    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, " hi ");
    press(&mut app, "enter");
    assert_eq!(app.tabs[0].lines[0].text, " hi ");
}

#[test]
fn ctrl_c_clears_then_quits_when_pressed_twice() {
    let hint = "ctrl-c again to quit";
    for set in [Regular, Vim, Emacs] {
        let mut app = App::new(set, 132, 36);
        type_text(&mut app, "hi");
        press(&mut app, "ctrl-c");
        assert!(app.tabs[0].input.is_empty(), "{set:?}");
        assert_eq!(app.notice, None, "{set:?}");

        press(&mut app, "ctrl-c");
        assert_eq!(app.notice.as_deref(), Some(hint), "{set:?}");
        assert!(find(&screen(&app), hint).is_some(), "{set:?}");
        assert!(!app.should_quit(), "{set:?}");

        press(&mut app, "esc");
        assert_eq!(app.notice, None, "{set:?}");
        press(&mut app, "ctrl-c");
        assert!(!app.should_quit(), "a key between starts over: {set:?}");

        app.handle(Event::Paste("x".to_string()));
        press(&mut app, "ctrl-c");
        assert!(!app.should_quit(), "so does a paste: {set:?}");
        assert!(app.tabs[0].input.is_empty(), "{set:?}");

        press(&mut app, "ctrl-c ctrl-c");
        assert!(app.should_quit(), "{set:?}");
    }
}

#[test]
fn alt_char_in_vim_acts_as_esc_then_char() {
    let mut app = App::new(Vim, 132, 36);
    app.tabs[0].lines = numbered(40);
    app.tabs[0].scroll = 3;
    app.handle(alt('j'));
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(app.tabs[0].scroll, 2);

    let mut app = App::new(Emacs, 132, 36);
    app.tabs[0].lines = numbered(40);
    app.tabs[0].scroll = 3;
    app.handle(alt('j'));
    assert_eq!(app.tabs[0].scroll, 3);
    assert!(app.tabs[0].input.is_empty());
}

#[test]
fn ctrl_u_clears_the_message_box_a_jump_filter_and_the_search_line() {
    for (set, jump, search) in [(Vim, "esc :", "esc /"), (Emacs, "alt-x", "ctrl-s")] {
        let mut app = App::new(set, 132, 36);
        type_text(&mut app, "hello there");
        press(&mut app, "ctrl-u");
        assert!(app.tabs[0].input.is_empty(), "{set:?}");

        press(&mut app, jump);
        type_text(&mut app, "acc");
        press(&mut app, "ctrl-u");
        assert_eq!(top_layer(&app), LayerKind::Jump, "{set:?}");
        assert!(app.layers[0].filter.is_empty(), "{set:?}");
        press(&mut app, "esc");

        press(&mut app, search);
        type_text(&mut app, "abc");
        press(&mut app, "ctrl-u");
        assert!(app.search.as_ref().unwrap().query.is_empty(), "{set:?}");
    }
}

fn top_layer(app: &App) -> LayerKind {
    app.layers.last().expect("a layer").kind
}

/// Option-left and option-right send `esc b` and `esc f`, which arrive as alt-b and alt-f.
#[test]
fn alt_b_and_alt_f_move_by_word_in_a_vim_line_and_other_alt_keys_still_split() {
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "one two");
    app.handle(alt('b'));
    type_text(&mut app, "x");
    app.handle(alt('f'));
    type_text(&mut app, "!");
    assert_eq!(app.tabs[0].input.text(), "one xtwo!");
    assert_eq!(app.mode, Mode::Input);

    app.handle(alt('x'));
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(app.tabs[0].input.text(), "one xtwo!");

    press(&mut app, ":");
    type_text(&mut app, "ab cd");
    app.handle(alt('b'));
    assert_eq!(top_layer(&app), LayerKind::Jump);
    type_text(&mut app, "x");
    assert_eq!(app.layers[0].filter.text(), "ab xcd");
}

#[test]
fn alt_i_in_vim_stays_in_input() {
    let mut app = App::new(Vim, 132, 36);
    app.handle(alt('i'));
    assert_eq!(app.mode, Mode::Input);
    assert!(app.tabs[0].input.is_empty());
}

#[test]
fn a_paste_sends_as_one_message_with_its_lines() {
    let (mut app, intents) = connected();
    app.handle(Event::Paste("line one\n\n    line two".to_string()));
    assert_eq!(app.tabs[0].input.text(), "line one\n\n    line two");
    press(&mut app, "enter");
    let sent = intents.try_recv().expect("one send");
    assert!(
        matches!(&sent, Intent::Send { text, .. } if text == "line one\n\n    line two"),
        "{sent:?}"
    );
    assert!(intents.try_recv().is_err(), "one message, not one a line");
}

const SIX_LINES: &str = "1\n2\n3\n4\n5\n6";
const BADGE: &str = "[Pasted text #1 +6 lines]";

#[test]
fn a_paste_containing_a_later_badge_is_sent_verbatim() {
    let mut app = App::new(Regular, 132, 36);
    let first = format!("literal [Pasted text #2 +6 lines]\n{SIX_LINES}");
    app.handle(Event::Paste(first.clone()));
    type_text(&mut app, " / ");
    app.handle(Event::Paste(SIX_LINES.to_string()));
    assert_eq!(app.tabs[0].input.sent(), format!("{first} / {SIX_LINES}"));
}

/// `a [badge] b` after `keys`, with `|` typed where the cursor is, and what it sends.
fn around_a_badge(keys: &str) -> (String, String) {
    let mut app = App::new(Regular, 132, 36);
    type_text(&mut app, "a ");
    app.handle(Event::Paste(SIX_LINES.to_string()));
    type_text(&mut app, " b");
    press(&mut app, keys);
    type_text(&mut app, "|");
    let input = &app.tabs[0].input;
    let held = input.badges().count();
    assert_eq!(held, usize::from(input.text().contains(BADGE)), "{keys}");
    (input.text().to_string(), input.sent())
}

#[test]
fn every_move_and_delete_takes_a_badge_whole() {
    let kept = |at: &str| {
        let text = at.replace('B', BADGE);
        let sent = at.replace('B', SIX_LINES);
        (text, sent)
    };
    let gone = |at: &str| (at.to_string(), at.to_string());
    let cases = [
        ("left left left", kept("a |B b")),
        ("home right right right", kept("a B| b")),
        ("left left alt-b", kept("a |B b")),
        ("home alt-f alt-f", kept("a B| b")),
        ("home right right del", gone("a | b")),
        ("left left bs", gone("a | b")),
        ("left left ctrl-w", gone("a | b")),
        ("left left ctrl-u", gone("| b")),
    ];
    for (keys, want) in cases {
        assert_eq!(around_a_badge(keys), want, "{keys}");
    }
}

#[test]
fn a_badges_text_pasted_again_right_after_it_is_typed_in_to_edit() {
    let (mut app, intents) = connected();
    app.handle(Event::Paste(SIX_LINES.to_string()));
    assert_eq!(app.tabs[0].input.text(), BADGE);
    app.handle(Event::Paste(SIX_LINES.to_string()));
    assert_eq!(app.tabs[0].input.text(), SIX_LINES);
    assert_eq!(app.tabs[0].input.badges().count(), 0);
    press(&mut app, "up");
    type_text(&mut app, "x");
    press(&mut app, "enter");
    let sends = sent(&intents);
    let edited = "1\n2\n3\n4\n5x\n6";
    let whole = matches!(&sends[..], [Intent::Send { text, .. }] if text == edited);
    assert!(whole, "{sends:?}");
}

#[test]
fn a_paste_of_up_to_five_lines_is_typed_into_the_box_and_a_field_gets_one_line() {
    let (mut app, _intents) = connected();
    app.handle(Event::Paste("1\n2\n3\n4\n5".to_string()));
    assert_eq!(app.tabs[0].input.text(), "1\n2\n3\n4\n5");
    press(&mut app, "esc /");
    app.handle(Event::Paste(SIX_LINES.to_string()));
    let query = app.search.as_ref().expect("the search line").query.text();
    assert_eq!(query, "1 2 3 4 5 6");
}

fn png(name: &str) -> Image {
    Image {
        name: name.to_string(),
        media_type: "image/png".to_string(),
        data: "iVBORw0KGgo=".to_string(),
    }
}

fn read_image(app: &App, path: Option<&str>) -> Intent {
    Intent::ReadImage {
        tab: app.tabs[0].id,
        path: path.map(str::to_string),
    }
}

#[test]
fn ctrl_v_and_an_empty_paste_read_the_clipboard_image_and_a_text_paste_does_not() {
    for set in [Regular, Vim, Emacs] {
        let (mut app, intents) = ready(set);
        press(&mut app, "ctrl-v");
        assert_eq!(sent(&intents), [read_image(&app, None)], "{set:?}");
        app.apply(Update::ImageRead {
            tab: app.tabs[0].id,
            image: Ok(png("clipboard")),
        });
        app.handle(Event::Paste(String::new()));
        assert_eq!(sent(&intents), [read_image(&app, None)], "{set:?}");
        app.apply(Update::ImageRead {
            tab: app.tabs[0].id,
            image: Ok(png("clipboard")),
        });
        app.handle(Event::Paste("text".to_string()));
        assert!(sent(&intents).is_empty(), "{set:?}");
        assert_eq!(app.tabs[0].input.text(), "[Image #1][Image #2]text");
    }
}

struct TempImages(std::path::PathBuf);

impl TempImages {
    fn new() -> TempImages {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gents-shell-images-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempImages(dir)
    }

    fn file(&self, name: &str) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, b"png").unwrap();
        path.display().to_string()
    }
}

impl Drop for TempImages {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_pasted_image_path_reads_that_file_and_types_the_paste_in_when_it_fails() {
    let files = TempImages::new();
    let shot = files.file("shot.png");
    let jpg = files.file("a b.JPG");
    let webp = files.file("a b.webp");
    let gif = files.file("a b.gif");
    let paths = [
        (shot.clone(), shot.clone()),
        (format!("'{jpg}'\n"), jpg.clone()),
        (format!("\"{webp}\""), webp.clone()),
        (gif.replace(' ', "\\ "), gif.clone()),
    ];
    for (pasted, path) in paths {
        let (mut app, intents) = ready(Regular);
        app.handle(Event::Paste(pasted.clone()));
        assert_eq!(sent(&intents), [read_image(&app, Some(&path))], "{pasted}");
        assert!(app.tabs[0].input.is_empty());
        app.apply(Update::ImageRead {
            tab: app.tabs[0].id,
            image: Err("No such file".to_string()),
        });
        assert_eq!(
            app.tabs[0].input.text(),
            pasted.trim_end_matches(['\n', '\r'])
        );
        assert_eq!(app.notice.as_deref(), Some("No such file"));
    }
    let notes = files.file("notes.txt");
    for typed in [
        "shot.png",
        "/tmp/notes.txt",
        "/tmp/a.png\n/tmp/b.png",
        &notes,
    ] {
        let (mut app, intents) = ready(Regular);
        app.handle(Event::Paste(typed.to_string()));
        assert!(sent(&intents).is_empty(), "{typed}");
        assert_eq!(app.tabs[0].input.text(), typed);
    }
}

#[test]
fn dropped_image_paths_attach_in_the_forms_terminal_emulators_send() {
    let files = TempImages::new();
    let name = "1797563781057-Screenshot 2026-12-17 at 10.16.19 PM.png";
    let path = files.file(name);
    let forms = [
        format!("'{path}' "),
        format!("\"{path}\" "),
        format!("{} ", path.replace(' ', "\\ ")),
    ];
    for pasted in &forms {
        let (mut app, intents) = ready(Regular);
        app.handle(Event::Paste(pasted.clone()));
        assert_eq!(sent(&intents), [read_image(&app, Some(&path))], "{pasted}");
        assert!(app.tabs[0].input.is_empty(), "{pasted}");
    }
    for typed in &forms {
        let (mut app, intents) = ready(Regular);
        type_text(&mut app, typed);
        assert_eq!(sent(&intents), [read_image(&app, Some(&path))], "{typed}");
        app.apply(Update::ImageRead {
            tab: app.tabs[0].id,
            image: Ok(png(name)),
        });
        assert_eq!(app.tabs[0].input.text(), "[Image #1]", "{typed}");
    }
    let apostrophe = files.file("it's shot.png");
    let pasted = format!("'{}' ", apostrophe.replace('\'', "'\\''"));
    let (mut app, intents) = ready(Regular);
    app.handle(Event::Paste(pasted.clone()));
    assert_eq!(
        sent(&intents),
        [read_image(&app, Some(&apostrophe))],
        "{pasted}"
    );
}

#[test]
fn a_typed_drop_consumes_its_trailing_space_and_sends_the_badge() {
    let files = TempImages::new();
    let name = "1797563781057-Screenshot 2026-12-17 at 10.16.19 PM.png";
    let path = files.file(name);
    for typed in [
        format!("'{path}' "),
        format!("\"{path}\" "),
        format!("{} ", path.replace(' ', "\\ ")),
    ] {
        let (mut app, intents) = ready(Regular);
        type_text(&mut app, "what is ");
        type_text(&mut app, &typed);
        assert_eq!(sent(&intents), [read_image(&app, Some(&path))], "{typed}");
        assert_eq!(app.tabs[0].input.text(), "what is ", "{typed}");
        app.apply(Update::ImageRead {
            tab: app.tabs[0].id,
            image: Ok(png(name)),
        });
        assert_eq!(app.tabs[0].input.text(), "what is [Image #1]", "{typed}");
        press(&mut app, "enter");
        sends(&intents, "what is [Image #1]", &[png(name)]);
    }
}

#[test]
fn a_typed_apostrophe_drop_attaches_and_sends_exact_text() {
    let files = TempImages::new();
    let name = "it's shot.png";
    let path = files.file(name);
    let typed = format!("'{}' ", path.replace('\'', "'\\''"));
    let (mut app, intents) = ready(Regular);
    type_text(&mut app, "what is ");
    type_text(&mut app, &typed);
    assert_eq!(sent(&intents), [read_image(&app, Some(&path))], "{typed}");
    assert_eq!(app.tabs[0].input.text(), "what is ");
    app.apply(Update::ImageRead {
        tab: app.tabs[0].id,
        image: Ok(png(name)),
    });
    assert_eq!(app.tabs[0].input.text(), "what is [Image #1]");
    press(&mut app, "enter");
    sends(&intents, "what is [Image #1]", &[png(name)]);
}

#[test]
fn image_detection_is_syntactic_and_a_failed_read_restores_the_paste() {
    let files = TempImages::new();
    let missing = files.0.join("missing shot.png").display().to_string();
    let quoted = format!("'{missing}' ");
    let (mut app, intents) = ready(Regular);
    app.handle(Event::Paste(quoted.clone()));
    assert_eq!(sent(&intents), [read_image(&app, Some(&missing))]);
    assert!(app.tabs[0].input.is_empty());
    app.apply(Update::ImageRead {
        tab: app.tabs[0].id,
        image: Err("No such file".to_string()),
    });
    assert_eq!(app.tabs[0].input.text(), quoted);
    assert_eq!(app.notice.as_deref(), Some("No such file"));

    let (mut app, intents) = ready(Regular);
    type_text(&mut app, "what is ");
    type_text(&mut app, &quoted);
    assert_eq!(sent(&intents), [read_image(&app, Some(&missing))]);
    assert_eq!(app.tabs[0].input.text(), "what is ");
    app.apply(Update::ImageRead {
        tab: app.tabs[0].id,
        image: Err("No such file".to_string()),
    });
    assert_eq!(app.tabs[0].input.text(), format!("what is {quoted}"));
    assert_eq!(app.notice.as_deref(), Some("No such file"));
}

#[test]
fn shell_words_resolve_posix_and_windows_image_paths() {
    let words: [(&str, &str); 8] = [
        (r"'/tmp/my shot.png' ", "/tmp/my shot.png"),
        (r#""/tmp/my shot.png" "#, "/tmp/my shot.png"),
        (r"/tmp/my\ shot.png ", "/tmp/my shot.png"),
        (r"C:\Users\me\shot.png ", r"C:\Users\me\shot.png"),
        (
            r"\\server\share\me\shot.png ",
            r"\\server\share\me\shot.png",
        ),
        (r"'C:\Users\me\my shot.png' ", r"C:\Users\me\my shot.png"),
        (r#""C:\Users\me\my shot.png" "#, r"C:\Users\me\my shot.png"),
        (r"C:\Users\me\my\ shot.png ", r"C:\Users\me\my shot.png"),
    ];
    for (word, path) in words {
        assert_eq!(shell_word(word), Some(path.to_string()), "{word}");
        assert_eq!(image_path(word), Some(path.to_string()), "{word}");
    }
    assert_eq!(image_path(r"C:\Users\me\notes.txt "), None);
    let windows = r"'C:\Users\me\my shot.png' ";
    assert_eq!(
        typed_image_suffix(windows),
        Some((windows.to_string(), r"C:\Users\me\my shot.png".to_string()))
    );
}

#[test]
fn typed_windows_image_paths_are_recognized_by_syntax() {
    for (typed, path) in [
        (r"C:\Users\me\shot.png ", r"C:\Users\me\shot.png"),
        (
            r"\\server\share\me\shot.png ",
            r"\\server\share\me\shot.png",
        ),
    ] {
        let (mut app, intents) = ready(Regular);
        type_text(&mut app, "what is ");
        type_text(&mut app, typed);
        assert_eq!(sent(&intents), [read_image(&app, Some(path))], "{typed}");
        assert_eq!(app.tabs[0].input.text(), "what is ", "{typed}");
        app.apply(Update::ImageRead {
            tab: app.tabs[0].id,
            image: Ok(png("shot.png")),
        });
        assert_eq!(app.tabs[0].input.text(), "what is [Image #1]", "{typed}");
    }
}

#[test]
fn typed_drops_while_a_read_is_out_queue_in_order() {
    let files = TempImages::new();
    let first = files.file("one.png");
    let second = files.file("two.png");
    let (mut app, intents) = ready(Regular);
    type_text(&mut app, "what is ");
    type_text(&mut app, &format!("'{first}' "));
    assert_eq!(sent(&intents), [read_image(&app, Some(&first))]);
    assert_eq!(app.tabs[0].input.text(), "what is ");
    type_text(&mut app, &format!("'{second}' "));
    assert!(sent(&intents).is_empty(), "one read is out at a time");
    assert_eq!(app.tabs[0].input.text(), "what is ");
    app.apply(Update::ImageRead {
        tab: app.tabs[0].id,
        image: Ok(png("one.png")),
    });
    assert_eq!(sent(&intents), [read_image(&app, Some(&second))]);
    assert_eq!(app.tabs[0].input.text(), "what is [Image #1]");
    app.apply(Update::ImageRead {
        tab: app.tabs[0].id,
        image: Ok(png("two.png")),
    });
    assert_eq!(app.tabs[0].input.text(), "what is [Image #1][Image #2]");
    assert_eq!(app.tabs[0].input.images(), [png("one.png"), png("two.png")]);
    press(&mut app, "enter");
    sends(
        &intents,
        "what is [Image #1][Image #2]",
        &[png("one.png"), png("two.png")],
    );
}

#[test]
fn sending_waits_for_an_image_read_and_carries_its_images() {
    let (mut app, intents) = ready(Regular);
    type_text(&mut app, "what is ");
    press(&mut app, "ctrl-v");
    press(&mut app, "enter");
    assert_eq!(sent(&intents), [read_image(&app, None)]);
    assert_eq!(app.notice.as_deref(), Some(READING_IMAGE));
    app.apply(Update::ImageRead {
        tab: app.tabs[0].id,
        image: Ok(png("clipboard")),
    });
    assert_eq!(app.tabs[0].input.text(), "what is [Image #1]");
    press(&mut app, "enter");
    let sends = sent(&intents);
    let carried = matches!(&sends[..], [Intent::Send { text, images, .. }]
        if text == "what is [Image #1]" && *images == [png("clipboard")]);
    assert!(carried, "{sends:?}");
}

/// `what is [Image #1]` sent with the clipboard's image in `s1`, and the request it went as.
fn sent_an_image() -> (App, std::sync::mpsc::Receiver<Intent>, String) {
    let (mut app, intents) = ready(Regular);
    app.tabs[0].session = Some("s1".to_string());
    type_text(&mut app, "what is ");
    press(&mut app, "ctrl-v");
    app.apply(Update::ImageRead {
        tab: app.tabs[0].id,
        image: Ok(png("clipboard")),
    });
    press(&mut app, "enter");
    let request = request_of(&sent(&intents));
    (app, intents, request)
}

fn read_sent(app: &App, request: &str) -> Intent {
    Intent::ReadSentImages {
        tab: app.tabs[0].id,
        session: "s1".to_string(),
        request: request.to_string(),
    }
}

fn sent_images(app: &App, request: &str, images: Result<Vec<Image>, String>) -> Update {
    Update::SentImages {
        tab: app.tabs[0].id,
        request: request.to_string(),
        images,
    }
}

fn sends(intents: &std::sync::mpsc::Receiver<Intent>, text: &str, images: &[Image]) {
    let sends = sent(intents);
    let carried = matches!(&sends[..], [Intent::Send { text: sent, images: carried, .. }]
        if sent == text && carried == images);
    assert!(carried, "{sends:?}");
}

#[test]
fn a_recalled_message_still_sending_takes_its_images_back() {
    let (mut app, intents, _) = sent_an_image();
    press(&mut app, "up");
    assert_eq!(app.tabs[0].input.text(), "what is [Image #1]");
    press(&mut app, "enter");
    sends(&intents, "what is [Image #1]", &[png("clipboard")]);
}

#[test]
fn a_recalled_message_reads_its_images_from_its_request() {
    let (mut app, intents, request) = sent_an_image();
    app.apply(item("s1", row_of("what is [Image #1]", "m1", &request)));
    assert!(app.sent.is_empty(), "the row took the line's place");
    press(&mut app, "up");
    assert_eq!(sent(&intents), [read_sent(&app, &request)]);
    type_text(&mut app, " too");
    press(&mut app, "enter");
    assert!(sent(&intents).is_empty());
    assert_eq!(app.notice.as_deref(), Some(READING_IMAGE));
    app.apply(sent_images(&app, &request, Ok(vec![png("clipboard")])));
    press(&mut app, "enter");
    sends(&intents, "what is [Image #1] too", &[png("clipboard")]);
}

#[test]
fn an_image_a_recall_cannot_read_is_never_sent_as_words() {
    let (mut app, intents) = ready(Regular);
    app.tabs[0].session = Some("s1".to_string());
    app.tabs[0].lines = vec![row_of("what is [Image #1]", "m1", "r1"), blank()];
    press(&mut app, "up");
    app.apply(sent_images(&app, "r1", Err("unreadable".to_string())));
    assert_eq!(app.notice.as_deref(), Some("unreadable"));
    crate::testing::drain(&intents);
    press(&mut app, "enter");
    assert!(sent(&intents).is_empty());
    let not_held = "Image #1 is no longer held: paste it again or delete it.";
    assert_eq!(app.notice.as_deref(), Some(not_held));
    press(&mut app, "bs enter");
    sends(&intents, "what is ", &[]);

    app.tabs[0].lines = you_said(&["see [Image #1]"]);
    press(&mut app, "up");
    assert!(
        sent(&intents).is_empty(),
        "a line with no request reads nothing"
    );
    press(&mut app, "enter");
    assert!(sent(&intents).is_empty());
    assert_eq!(app.notice.as_deref(), Some(not_held));
}

#[test]
fn a_read_for_a_message_the_walk_left_is_dropped() {
    let (mut app, intents) = ready(Regular);
    app.tabs[0].session = Some("s1".to_string());
    app.tabs[0].lines = vec![
        row_of("a [Image #1]", "m1", "r1"),
        blank(),
        row_of("b [Image #1]", "m2", "r2"),
        blank(),
    ];
    press(&mut app, "up up");
    assert_eq!(
        sent(&intents),
        [read_sent(&app, "r2"), read_sent(&app, "r1")]
    );
    app.apply(sent_images(&app, "r2", Ok(vec![png("b")])));
    app.apply(sent_images(&app, "r1", Ok(vec![png("a")])));
    press(&mut app, "enter");
    sends(&intents, "a [Image #1]", &[png("a")]);
}

#[test]
fn an_unsent_skill_returns_with_its_images_after_new_text() {
    let (mut app, _intents) = ready(Regular);
    let id = app.tabs[0].id;
    app.tabs[0].input.set("next ");
    app.tabs[0].input.attach(png("kept"));
    let skill = Intent::SendSkill {
        tab: id,
        session: None,
        agent: app.tabs[0].agent_id.clone(),
        skill: "review".into(),
        text: "this [Image #1]".into(),
        images: vec![png("returned")],
    };
    app.apply(skill.unsent_submission().unwrap());
    let input = &app.tabs[0].input;
    assert_eq!(input.text(), "next [Image #1]\n/review this [Image #2]");
    assert_eq!(input.images(), [png("kept"), png("returned")]);
}

#[test]
fn a_failed_read_says_why_and_lets_the_box_send() {
    let (mut app, intents) = ready(Regular);
    press(&mut app, "ctrl-v");
    app.apply(Update::ImageRead {
        tab: app.tabs[0].id,
        image: Err("No image on the clipboard.".to_string()),
    });
    assert_eq!(app.notice.as_deref(), Some("No image on the clipboard."));
    type_text(&mut app, "hi");
    press(&mut app, "enter");
    let sends = sent(&intents);
    assert!(matches!(&sends[..], [_, Intent::Send { .. }]), "{sends:?}");
}

#[test]
fn an_image_no_read_asked_for_is_dropped() {
    let (mut app, _intents) = ready(Regular);
    app.apply(Update::ImageRead {
        tab: app.tabs[0].id,
        image: Ok(png("left behind by a node switch")),
    });
    assert!(app.tabs[0].input.is_empty());
}

#[test]
fn a_goal_refuses_an_image_and_keeps_the_box() {
    let (mut app, intents) = ready(Regular);
    type_text(&mut app, "/goal ");
    press(&mut app, "ctrl-v");
    app.apply(Update::ImageRead {
        tab: app.tabs[0].id,
        image: Ok(png("clipboard")),
    });
    type_text(&mut app, " fix it");
    press(&mut app, "enter");
    assert!(
        !sent(&intents)
            .iter()
            .any(|intent| matches!(intent, Intent::SetGoal { .. })),
        "a goal takes text only"
    );
    assert_eq!(app.notice.as_deref(), Some(IMAGES_ONLY_IN_MESSAGES));
    assert_eq!(app.tabs[0].input.images(), [png("clipboard")]);
}

fn ready(set: KeySet) -> (App, std::sync::mpsc::Receiver<Intent>) {
    let (mut app, intents) = crate::testing::connected(set, 132, 36);
    app.agents = crate::sample::agents();
    (app, intents)
}

#[test]
fn modified_enter_and_ctrl_j_break_the_line_and_enter_sends_every_line() {
    for set in [Regular, Vim, Emacs] {
        for newline in ["shift-enter", "alt-enter", "ctrl-enter", "ctrl-j"] {
            let (mut app, intents) = ready(set);
            type_text(&mut app, "one");
            press(&mut app, newline);
            type_text(&mut app, "two");
            assert_eq!(app.tabs[0].input.text(), "one\ntwo", "{set:?} {newline}");
            press(&mut app, "enter");
            let sends = sent(&intents);
            let whole = matches!(&sends[..], [Intent::Send { text, .. }] if text == "one\ntwo");
            assert!(whole, "{set:?} {newline}: {sends:?}");
        }
    }
}

#[test]
fn up_and_down_cross_the_lines_then_do_what_a_one_line_box_does() {
    for (set, up, down) in [
        (Regular, "up", "down"),
        (Vim, "up", "down"),
        (Emacs, "ctrl-p", "ctrl-n"),
    ] {
        let mut app = App::new(set, 132, 36);
        app.tabs[0].lines = numbered(80);
        type_text(&mut app, "one");
        press(&mut app, "shift-enter");
        type_text(&mut app, "two");
        press(&mut app, up);
        type_text(&mut app, "!");
        assert_eq!(app.tabs[0].input.text(), "one!\ntwo", "{set:?}");
        assert_eq!(app.tabs[0].scroll, 0, "{set:?}");
        press(&mut app, up);
        assert_eq!(
            app.tabs[0].scroll, 0,
            "{set:?}: up from the first line never scrolls"
        );
        press(&mut app, down);
        type_text(&mut app, "?");
        assert_eq!(app.tabs[0].input.text(), "one!\ntwo?", "{set:?}");
        press(&mut app, down);
        assert_eq!(
            app.tabs[0].scroll, 0,
            "{set:?}: down from the last line never scrolls"
        );
    }
}

#[test]
fn the_box_grows_to_six_rows_then_scrolls_and_the_conversation_gives_way() {
    let mut app = App::new(Regular, 132, 36);
    app.tabs[0].lines = numbered(80);
    let row_of = |app: &App, text: &str| find(&screen(app), text).map(|(row, _)| row);
    let end = row_of(&app, "message 79").expect("the conversation's end");
    type_text(&mut app, "line 1");
    for n in 2..=8 {
        press(&mut app, "shift-enter");
        type_text(&mut app, &format!("line {n}"));
    }
    assert_eq!(row_of(&app, "message 79"), Some(end - 5));
    let rows = |app: &App| -> Vec<Option<u16>> {
        (1..=8).map(|n| row_of(app, &format!("line {n}"))).collect()
    };
    // Under the conversation's new last row and the box's top edge.
    let top = end - 3;
    let shown = |first: u16| (1..=8).map(move |n| (first..first + 6).contains(&n));
    let at = |first: u16| -> Vec<Option<u16>> {
        shown(first)
            .zip(1..)
            .map(|(on, n)| on.then_some(top + n - first))
            .collect()
    };
    assert_eq!(rows(&app), at(3));
    let mut terminal = Terminal::new(TestBackend::new(132, 36)).unwrap();
    terminal.draw(|frame| draw::draw(&app, frame)).unwrap();
    terminal.backend_mut().assert_cursor_position((38, top + 5));
    press(&mut app, "up up up up up up up");
    assert_eq!(rows(&app), at(1));
    terminal.draw(|frame| draw::draw(&app, frame)).unwrap();
    terminal.backend_mut().assert_cursor_position((38, top));
}

#[test]
fn in_the_smallest_window_the_box_grows_only_while_the_conversation_keeps_a_row() {
    for width in [60, 40] {
        let mut app = App::new(Regular, width, 16);
        app.tabs[0].lines = numbered(80);
        app.tabs[0].running = crate::sample::running();
        let rows = app.tabs[0].running.len();
        for n in 1..=8 {
            type_text(&mut app, &format!("line {n}"));
            press(&mut app, "shift-enter");
        }
        let s = screen(&app);
        assert!(find(&s, "message 79").is_some(), "{width}: {s:#?}");
        let shown = (1..=8).filter(|n| find(&s, &format!("line {n}")).is_some());
        assert_eq!(shown.count(), 7 - rows - 1, "{width}: {s:#?}");
    }
}

#[test]
fn a_phone_resize_draws_each_size() {
    let mut app = App::new(Regular, 132, 36);
    app.tabs[0].lines = numbered(40);
    app.handle(Event::Resize(45, 21));
    let s = screen(&app);
    assert!(find(&s, "message 39").is_some(), "{s:#?}");
    assert_eq!(find(&s, "Window too small"), None);
    app.handle(Event::Resize(39, 21));
    assert!(find(&screen(&app), "Window too small").is_some());
    app.handle(Event::Resize(45, 21));
    let s = screen(&app);
    assert!(find(&s, "message 39").is_some(), "{s:#?}");
}

/// `/goal` and `more` lines under it, with the slash list open.
fn goal_and_lines(width: u16, height: u16, more: usize) -> App {
    let mut app = App::new(Regular, width, height);
    type_text(&mut app, "/goal");
    for n in 1..=more {
        press(&mut app, "shift-enter");
        type_text(&mut app, &format!("step {n}"));
    }
    assert!(app.slash.is_some());
    app
}

#[test]
fn the_slash_list_keeps_a_row_over_a_grown_box_in_the_smallest_windows() {
    const GOAL_ROW: &str = "/goal      set a goal";
    for height in [16, 17] {
        let mut app = goal_and_lines(60, height, 5);
        let s = screen(&app);
        let (row, column) = find(&s, GOAL_ROW).expect("the list's row");
        assert!(find(&s, "step 5").is_some(), "{height}: {s:#?}");
        app.handle(Event::Mouse(ratatui::crossterm::event::MouseEvent {
            kind: ratatui::crossterm::event::MouseEventKind::Down(
                ratatui::crossterm::event::MouseButton::Left,
            ),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(app.slash, None, "{height}: the click ran the row");
    }
    let app = goal_and_lines(132, 36, 5);
    assert_eq!(
        find(&screen(&app), "step 5").map(|(row, _)| row),
        Some(31),
        "where there is room the box keeps its six rows"
    );
}

#[test]
fn many_running_rows_in_the_smallest_window_leave_the_box_drawn() {
    let mut app = App::new(Regular, 60, 16);
    app.tabs[0].lines = numbered(3);
    app.tabs[0].running = (0..3).flat_map(|_| crate::sample::running()).collect();
    assert!(app.tabs[0].running.len() >= 8);
    type_text(&mut app, "hi");
    press(&mut app, "esc ctrl-f");
    let s = screen(&app);
    assert!(find(&s, "> hi").is_some(), "{s:#?}");
}

#[test]
fn a_click_on_the_grown_box_starts_typing_in_it() {
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "one");
    press(&mut app, "shift-enter");
    type_text(&mut app, "two");
    press(&mut app, "esc");
    let (row, column) = find(&screen(&app), "one").expect("the box's first line");
    app.handle(Event::Mouse(ratatui::crossterm::event::MouseEvent {
        kind: ratatui::crossterm::event::MouseEventKind::Down(
            ratatui::crossterm::event::MouseButton::Left,
        ),
        column,
        row: row - 1,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(app.mode, Mode::Input);
}

#[test]
fn line_keys_take_the_cursors_line_in_a_box_of_lines() {
    let cases = [
        ("home", "one\n|two"),
        ("super-left", "one\n|two"),
        ("ctrl-a", "one\n|two"),
        ("home end", "one\ntwo|"),
        ("super-right", "one\ntwo|"),
        ("ctrl-u", "one\n|"),
        ("super-bs", "one\n|"),
        ("alt-bs", "one\n|"),
        ("ctrl-bs", "one\n|"),
        ("alt-left", "one\n|two"),
        ("ctrl-left", "one\n|two"),
        ("home alt-right", "one\ntwo|"),
        ("home ctrl-right", "one\ntwo|"),
    ];
    for set in [Regular, Vim, Emacs] {
        for (keys, want) in cases {
            let mut app = App::new(set, 132, 36);
            type_text(&mut app, "one");
            press(&mut app, "shift-enter");
            type_text(&mut app, "two");
            press(&mut app, keys);
            type_text(&mut app, "|");
            assert_eq!(app.tabs[0].input.text(), want, "{set:?} {keys}");
        }
    }
}

#[test]
fn a_paste_in_normal_mode_goes_into_the_box() {
    let (mut app, _intents) = connected();
    press(&mut app, "esc");
    assert_eq!(app.mode, Mode::Normal);
    app.handle(Event::Paste("hi".to_string()));
    assert_eq!(app.mode, Mode::Input);
    assert_eq!(app.tabs[0].input.text(), "hi");
}

#[test]
fn a_paste_into_the_jump_bar_stays_on_one_line() {
    let mut app = App::new(Vim, 132, 36);
    press(&mut app, "esc");
    press(&mut app, ":");
    app.handle(Event::Paste("tab\nclose".to_string()));
    assert_eq!(
        app.layers.last().expect("the bar").filter.text(),
        "tab close"
    );
    assert!(app.tabs[0].input.is_empty());
}

#[test]
fn a_sent_message_keeps_its_blank_lines_and_indent() {
    let mut tab = Tab::new_session();
    tab.lines = vec![ChatLine {
        text: "one\n\n    two".to_string(),
        tone: Tone::You,
        item: None,
        change: None,
        under: None,
        tool: None,
        request: None,
    }];
    let rows: Vec<String> = tab
        .wrapped_rows(40)
        .into_iter()
        .map(|(row, _)| row)
        .collect();
    let edge = " ".repeat(33);
    assert_eq!(
        rows,
        [
            String::new(),
            format!("{edge}one"),
            edge.clone(),
            format!("{edge}    two"),
            String::new()
        ]
    );
}

#[test]
fn pasted_newline_sends_that_line() {
    let mut app = App::new(Vim, 132, 36);
    for code in [KeyCode::Char('a'), KeyCode::Enter, KeyCode::Char('b')] {
        app.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }
    assert_eq!(app.tabs[0].lines[0].text, "a");
    assert_eq!(
        app.tabs[0]
            .lines
            .iter()
            .filter(|l| l.tone == Tone::You)
            .count(),
        1
    );
    assert_eq!(app.tabs[0].input.text(), "b");
}

#[test]
fn scroll_never_runs_past_the_content() {
    let mut app = App::new(Vim, 132, 36);
    app.tabs[0].welcome = false;
    app.tabs[0].lines = numbered(40);
    press(&mut app, "esc");
    for _ in 0..100 {
        press(&mut app, "k");
    }
    let s = screen(&app);
    assert_eq!(find(&s, "message 0 "), Some((3, 30)));
    let top = app.tabs[0].scroll;
    assert_eq!(top, 40 - 27);

    press(&mut app, "j");
    assert_eq!(app.tabs[0].scroll, top - 1);
    assert_eq!(find(&screen(&app), "message 1 "), Some((3, 30)));

    press(&mut app, "i");
    type_text(&mut app, "hi");
    press(&mut app, "enter");
    assert_eq!(app.tabs[0].scroll, 0);
}

#[test]
fn gg_and_shift_g_or_alt_angles_go_to_the_top_and_bottom() {
    for (set, top, bottom) in [(Vim, "esc g g", "G"), (Emacs, "alt-<", "alt->")] {
        let mut app = App::new(set, 132, 36);
        app.tabs[0].welcome = false;
        app.tabs[0].lines = numbered(40);
        press(&mut app, top);
        assert_eq!(app.tabs[0].scroll, 40 - 27, "{set:?}");
        assert_eq!(find(&screen(&app), "message 0 "), Some((3, 30)), "{set:?}");
        press(&mut app, bottom);
        assert_eq!(app.tabs[0].scroll, 0, "{set:?}");
    }

    let mut app = App::new(Vim, 132, 36);
    press(&mut app, "esc h G");
    assert_eq!(app.focus, Pane::Sessions);
    let rows = app.session_rows();
    let last = rows.iter().rposition(SidebarRow::selectable).unwrap();
    assert!(last > 0);
    assert_eq!(app.sessions_sel, last);
    press(&mut app, "g g");
    assert_eq!(app.sessions_sel, first_selectable(&rows));
}

#[test]
fn scroll_comes_back_at_once_after_the_window_grows() {
    let mut app = App::new(Vim, 70, 24);
    app.tabs[0].welcome = false;
    app.tabs[0].lines = numbered(40);
    press(&mut app, "esc");
    for _ in 0..100 {
        press(&mut app, "k");
    }
    app.handle(Event::Resize(132, 36));
    press(&mut app, "j");
    assert_eq!(app.tabs[0].scroll, 40 - 27 - 1);
}

#[test]
fn scrolling_at_too_small_does_nothing() {
    let mut app = App::new(Vim, 132, 36);
    app.tabs[0].lines = numbered(40);
    press(&mut app, "esc");
    app.handle(Event::Resize(40, 10));
    press(&mut app, "k");
    assert_eq!(app.tabs[0].scroll, 0);
}

#[test]
fn cursor_sits_at_the_text_end() {
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "hello");
    let mut terminal = Terminal::new(TestBackend::new(132, 36)).unwrap();
    terminal.draw(|frame| draw::draw(&app, frame)).unwrap();
    terminal.backend_mut().assert_cursor_position((37, 31));
    assert_eq!(find(&screen(&app), "hello"), Some((31, 32)));
}

#[test]
fn a_long_line_wraps_and_keeps_its_start_above_the_line_shift_enter_opens() {
    let mut app = App::new(Regular, 70, 24);
    let long = "word ".repeat(20);
    type_text(&mut app, long.trim_end());
    press(&mut app, "shift-enter");
    type_text(&mut app, "next");
    let screen = screen(&app);
    let (first, x) = find(&screen, "word word").expect("the long line's start");
    let (next, _) = find(&screen, "next").expect("the new line");
    assert_eq!(next - first, 2, "{screen:?}");
    let mut terminal = Terminal::new(TestBackend::new(70, 24)).unwrap();
    terminal.draw(|frame| draw::draw(&app, frame)).unwrap();
    terminal.backend_mut().assert_cursor_position((x + 4, next));
    press(&mut app, "up");
    terminal.draw(|frame| draw::draw(&app, frame)).unwrap();
    terminal
        .backend_mut()
        .assert_cursor_position((x + 4, next - 1));
}

#[test]
fn the_cursor_is_hidden_unless_typing_goes_to_the_box() {
    let mut app = App::new(Vim, 132, 36);
    press(&mut app, "esc");
    let mut terminal = Terminal::new(TestBackend::new(132, 36)).unwrap();
    terminal.draw(|frame| draw::draw(&app, frame)).unwrap();
    assert!(!terminal.backend().cursor_visible());

    press(&mut app, "i");
    terminal.draw(|frame| draw::draw(&app, frame)).unwrap();
    assert!(terminal.backend().cursor_visible());
}

#[test]
fn long_and_wide_text_keeps_the_cursor_in_the_box() {
    let mut app = App::new(Vim, 70, 24);
    type_text(&mut app, &"日".repeat(100));
    let mut terminal = Terminal::new(TestBackend::new(70, 24)).unwrap();
    terminal.draw(|frame| draw::draw(&app, frame)).unwrap();
    let position = terminal.backend().cursor_position();
    assert_eq!(position.y, 19);
    assert!(position.x >= 6 && position.x < 66, "{position:?}");
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(2, 19)].symbol(), "▎");
    assert_eq!((buf[(66, 19)].symbol(), buf[(67, 19)].symbol()), (" ", " "));
    press(&mut app, "bs");
    assert_eq!(app.tabs[0].input.text().chars().count(), 99);
}

#[test]
fn hints_give_way_to_text() {
    let mut app = App::new(Vim, 132, 36);
    assert!(screen(&app)[31].contains("enter send"));
    type_text(&mut app, "hi");
    let s = screen(&app);
    assert!(!s[31].contains("enter send"));
    assert_eq!(find(&s, "Message Engineer"), None);
}

#[test]
fn each_tab_keeps_its_own_draft() {
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "one");
    app.tabs.push(Tab::new_session());
    app.active = 1;
    assert!(find(&screen(&app), "one").is_none());
    type_text(&mut app, "two");
    app.active = 0;
    assert_eq!(app.tabs[0].input.text(), "one");
}

#[test]
fn wrap_breaks_at_spaces_and_between_graphemes_by_display_width() {
    for (text, width, rows) in [
        ("alpha beta gamma", 10, &["alpha beta", "gamma"][..]),
        ("alpha beta", 7, &["alpha", "beta"]),
        ("aaaaaaaaaaaa", 5, &["aaaaa", "aaaaa", "aa"]),
        ("ab cccccccc", 5, &["ab", "ccccc", "ccc"]),
        ("abcdefghij  klmnopqrst", 10, &["abcdefghij", "klmnopqrst"]),
        ("one  two", 4, &["one", "two"]),
        ("", 5, &[""]),
        ("世界世界", 3, &["世", "界", "世", "界"]),
        ("日本語", 5, &["日本", "語"]),
        ("日本", 1, &["日", "本"]),
        ("a✔\u{fe0f}", 2, &["a", "✔\u{fe0f}"]),
        ("👩\u{200d}💻", 3, &["👩\u{200d}💻"]),
    ] {
        assert_eq!(wrap(text, width), rows, "{text:?} at {width}");
    }
}

fn session_app() -> App {
    let mut app = App::new(Vim, 132, 36);
    enter_on_session(&mut app, "pack registry");
    assert_eq!(app.mode, Mode::Normal);
    app
}

#[test]
fn rows_sit_directly_above_the_message_box() {
    let app = session_app();
    let s = screen(&app);
    assert_eq!(find(&s, "Reviewer    auth grouping"), Some((26, 32)));
    assert_eq!(find(&s, "! Researcher  registry login"), Some((27, 30)));
    assert_eq!(find(&s, "change unit cli ux"), Some((28, 32)));
    assert_eq!(find(&s, "✓ 1 finished"), Some((29, 30)));
    assert_eq!(find(&s, "reading crates/gents-cli"), Some((26, 94)));
    let buf = buffer(&app);
    assert_ne!(buf[(28, 29)].bg, theme::FIELD);
    assert_eq!(buf[(28, 30)].bg, theme::FIELD);
}

#[test]
fn a_long_running_row_keeps_its_status_apart_from_its_title() {
    let mut app = session_app();
    let row = &mut app.tabs[0].running[3];
    row.state = RunState::Done;
    row.name = "wf-read-only".to_string();
    row.job = "Disk scan: modules summary.".to_string();
    row.status = "finished".to_string();
    let s = screen(&app);
    let title = "✓ wf-read-only Disk scan: modules summary.";
    let (y, x) = find(&s, title).expect("the whole title");
    let after = &s[usize::from(y)]
        .chars()
        .skip(usize::from(x))
        .collect::<String>();
    let status = after[title.len()..].trim_start();
    assert!(status.starts_with("finished"), "{after:?}");
    let end = |text: &str| find(&s, text).map(|at| at.1 + text.chars().count() as u16);
    assert_eq!(
        end("reading crates/gents-cli"),
        end("finished"),
        "the statuses end on one column"
    );

    let mut app = session_app();
    app.handle(Event::Resize(60, 36));
    app.tabs[0].running[0].job = "a title much longer than the row has room for".into();
    let s = screen(&app);
    let (y, _) = find(&s, "Reviewer    a").expect("the row");
    let shown = &s[usize::from(y)];
    let cut = shown.find('…').expect("the title is cut");
    let status = shown
        .find("reading crates/gents-cli")
        .expect("the status whole");
    assert!(cut < status, "{shown:?}");
}

#[test]
fn a_tab_with_nothing_running_has_no_rows() {
    let s = screen(&App::new(Vim, 132, 36));
    assert_eq!(find(&s, "auth grouping"), None);
    assert_eq!(find(&s, "select"), None);
}

#[test]
fn the_conversation_gives_up_a_row_for_each() {
    let mut app = session_app();
    app.tabs[0].lines = numbered(100);
    app.tabs[0].prompts.clear();
    assert_eq!(find(&screen(&app), "message 99").map(|at| at.0), Some(25));
}

#[test]
fn the_running_rows_are_entered_and_left_at_their_edges() {
    let mut app = session_app();
    press(&mut app, "i ctrl-up");
    assert_eq!(app.tabs[0].running_sel, Some(3));
    let s = screen(&app);
    assert!(find(&s, "enter list   j/k move   esc back").is_some());
    press(&mut app, "down");
    assert_eq!(app.tabs[0].running_sel, None);
    assert_eq!(app.ctx(), KeyCtx::Input);
    type_text(&mut app, "x");
    press(&mut app, "ctrl-up");
    assert_eq!(app.tabs[0].running_sel, Some(3), "with text in the box too");

    let mut app = session_app();
    press(&mut app, "i ctrl-up up up up up");
    assert_eq!(app.tabs[0].running_sel, None);
    assert_eq!(app.mode, Mode::Normal);

    let mut app = session_app();
    press(&mut app, "j");
    assert_eq!(app.tabs[0].running_sel, Some(0));
    press(&mut app, "k");
    assert_eq!(app.tabs[0].running_sel, None);
    assert_eq!(app.ctx(), KeyCtx::Normal);
    press(&mut app, "j j j j j j j");
    assert_eq!(app.tabs[0].running_sel, Some(3));
    press(&mut app, "ctrl-w h");
    assert_eq!(app.focus, Pane::Sessions);
    assert_eq!(app.tabs[0].running_sel, None);

    let mut app = session_app();
    app.tabs[0].lines = numbered(100);
    press(&mut app, "k k j");
    assert_eq!((app.tabs[0].scroll, app.tabs[0].running_sel), (1, None));
    press(&mut app, "j");
    assert_eq!((app.tabs[0].scroll, app.tabs[0].running_sel), (0, None));
    press(&mut app, "j");
    assert_eq!(app.tabs[0].running_sel, Some(0));

    let mut app = session_app();
    press(&mut app, "ctrl-w j");
    assert_eq!(app.tabs[0].running_sel, Some(0));
    press(&mut app, "ctrl-w k");
    assert_eq!(app.tabs[0].running_sel, None);
}

/// The sidebar shows the subagent and takes the keys where it docks; a narrow window opens it
/// as a layer. The tab, and its box, stay on the parent.
#[test]
fn enter_on_a_subagent_shows_it_in_the_sidebar() {
    let mut app = session_app();
    let before = app.tabs[0].clone();
    press(&mut app, "j enter");
    let opened = Tab {
        sidebar: true,
        ..before
    };
    assert_eq!(app.tabs[0], opened, "the tab still shows the parent");
    assert_eq!((app.focus, app.ctx()), (Pane::Sidebar, KeyCtx::Normal));
    let pane = right_pane(&app);
    for text in ["Subagent: Reviewer", "Checking the new"] {
        assert!(find(&pane, text).is_some(), "{text}: {pane:#?}");
    }
    let s = screen(&app);
    for text in ["packs  with Engineer", "Moving them", "Message Engineer"] {
        assert!(find(&s, text).is_some(), "{text}");
    }

    let mut narrow = App::new(Vim, 70, 24);
    narrow.open_session(session_row("pack registry"));
    press(&mut narrow, "shift-f6 j enter");
    assert_eq!(kinds(&narrow), [LayerKind::Sidebar]);
    assert!(find(&screen(&narrow), "Subagent: Reviewer").is_some());
    press(&mut narrow, "esc");
    assert!(narrow.layers.is_empty(), "esc closes it as other views");
}

/// Picking an open session again reads it again, unless its tab follows a turn it sent: a
/// resume under a streaming turn could repeat or drop its text. Another client's turn is not
/// streamed here, so it does not block the reread, and ctrl-c still stops it.
#[test]
fn picking_an_open_session_again_rereads_it_unless_it_follows_its_own_turn() {
    let (mut app, intents) = with_runtime_agents();
    let listed = Session {
        agent: "local:default".to_string(),
        ..listed("s1", Day::Today, SessionState::Idle)
    };
    app.apply(Update::Sessions(vec![listed]));
    let row = app
        .session_rows()
        .iter()
        .position(|row| row.text.contains("s1"))
        .expect("the session's row");
    let open = Intent::Open {
        session: "s1".to_string(),
        agent: "local:default".to_string(),
    };
    app.open_session(row);
    assert_eq!(intents.try_recv(), Ok(open.clone()));

    app.open_session(row);
    assert_eq!(intents.try_recv(), Ok(open.clone()), "picked again");
    assert_eq!(app.tabs.len(), 1);

    app.apply(turn("t1"));
    app.open_session(row);
    assert_eq!(intents.try_recv(), Ok(open.clone()), "a foreign turn");
    press(&mut app, "ctrl-c");
    let stop = Intent::Interrupt {
        session: "s1".to_string(),
        agent: "local:default".to_string(),
        turn: "t1".to_string(),
    };
    assert_eq!(intents.try_recv(), Ok(stop), "ctrl-c still stops it");

    type_text(&mut app, "hi");
    press(&mut app, "enter");
    let request = request_of(&sent(&intents));
    app.apply(turn(&request));
    app.open_session(row);
    assert!(intents.try_recv().is_err(), "its own turn is left alone");
    assert_eq!((app.tabs.len(), app.active), (1, 0));
    app.apply(ended(&request));
    app.open_session(row);
    assert_eq!(intents.try_recv(), Ok(open), "once it ends");

    let mut app = App::new(Vim, 132, 36);
    enter_on_session(&mut app, "flaky");
    press(&mut app, "i");
    type_text(&mut app, "hi");
    press(&mut app, "enter");
    let lines = app.tabs[0].lines.clone();
    enter_on_session(&mut app, "flaky");
    assert_eq!(
        app.tabs[0].lines, lines,
        "the sample keeps nothing to reread"
    );
}

fn subagent(name: &str, state: RunState, session: &str) -> Running {
    Running {
        name: name.to_string(),
        job: format!("{name} job"),
        status: "working".to_string(),
        state,
        opens: Opens::Agent(session.to_string()),
    }
}

fn running(session: &str, rows: Vec<Running>) -> Update {
    Update::Running {
        session: session.to_string(),
        rows,
    }
}

/// A connected tab on session `s1` of agent `local:default`, with two subagents.
fn with_subagents() -> (App, std::sync::mpsc::Receiver<Intent>) {
    let (mut app, intents) = with_runtime_agents();
    app.tabs[0].session = Some("s1".to_string());
    app.tabs[0].name = "fix login".to_string();
    app.apply(running(
        "s1",
        vec![
            subagent("researcher", RunState::Working, "c1"),
            subagent("triage", RunState::Done, "c2"),
        ],
    ));
    (app, intents)
}

/// The subagent's session opens on the parent's connection. Its updates reach the sidebar,
/// drawn as the tab draws a conversation, and the parent's reach the tab, whose box still
/// messages the parent. Another subagent takes its place.
#[test]
fn a_subagent_streams_into_the_sidebar_beside_its_parent() {
    let (mut app, intents) = with_subagents();
    let rows = vec![
        subagent("researcher", RunState::Working, "c1"),
        subagent("triage", RunState::Working, "c2"),
    ];
    app.apply(running("s1", rows));
    press(&mut app, "ctrl-up up enter");
    let open = |session: &str| Intent::Open {
        session: session.to_string(),
        agent: "local:default".to_string(),
    };
    assert_eq!(sent(&intents), [open("c1")]);

    app.apply(Update::Opened {
        session: "c1".to_string(),
        lines: vec![said("looking", Tone::Reply, "r1")],
    });
    app.apply(item("c1", said("found it", Tone::Reply, "r2")));
    app.apply(item("s1", said("still going", Tone::Reply, "p1")));
    assert_eq!(
        app.tabs[0].lines,
        [said("still going", Tone::Reply, "p1"), blank()]
    );
    let pane = right_pane(&app);
    for text in ["Subagent: researcher", "looking", "found it"] {
        assert!(find(&pane, text).is_some(), "{text}: {pane:#?}");
    }
    assert_eq!(find(&pane, "still going"), None);
    let (row, column) = find(&screen(&app), "found it").expect("the reply");
    assert_eq!(buffer(&app)[(column, row)].fg, theme::DEFAULT);

    press(&mut app, "i");
    type_text(&mut app, "hi");
    press(&mut app, "enter");
    let sends = sent(&intents);
    let send = Intent::Send {
        tab: app.tabs[0].id,
        session: Some("s1".to_string()),
        agent: "local:default".to_string(),
        text: "hi".to_string(),
        request: request_of(&sends),
        images: Vec::new(),
        steer: false,
    };
    assert_eq!(sends, [send]);

    press(&mut app, "esc j j enter");
    assert_eq!(sent(&intents), [open("c2")]);
    let pane = right_pane(&app);
    assert!(find(&pane, "Subagent: triage").is_some(), "{pane:#?}");
    assert_eq!(find(&pane, "looking"), None);
}

#[test]
fn a_lost_connection_opens_no_subagent() {
    let (mut app, intents) = with_subagents();
    app.apply(Update::Connection(Connection::Lost("gone".to_string())));
    press(&mut app, "ctrl-up up enter");
    assert!(intents.try_recv().is_err());
    assert_eq!(app.subagent, None);
    assert!(!right_is_shown(&app));
    assert_eq!(app.notice.as_deref(), Some("gone"));
}

/// The sidebar that shows a subagent stops the subagent's turn while it has the keys, docked
/// or as a layer; elsewhere the tab's turn stops.
#[test]
fn stopping_on_the_subagent_view_stops_the_subagent() {
    let stop = |session: &str, turn: &str| Intent::Interrupt {
        session: session.to_string(),
        agent: "local:default".to_string(),
        turn: turn.to_string(),
    };
    let opened = |set, size: (u16, u16)| {
        let (mut app, intents) = with_subagents();
        app.keymap = Keymap::new(set);
        app.handle(Event::Resize(size.0, size.1));
        press(&mut app, "ctrl-up up enter");
        for (session, turn) in [("s1", "t0"), ("c1", "t1")] {
            app.apply(Update::Turn {
                session: session.to_string(),
                turn: turn.to_string(),
            });
        }
        sent(&intents);
        (app, intents)
    };
    for (set, keys) in [
        (Regular, "ctrl-c"),
        (Emacs, "ctrl-c"),
        (Vim, "ctrl-c"),
        (Vim, "s"),
    ] {
        for size in [(132, 36), (70, 24)] {
            let (mut app, intents) = opened(set, size);
            press(&mut app, keys);
            assert_eq!(
                sent(&intents),
                [stop("c1", "t1")],
                "{set:?} {keys} {size:?}"
            );
        }
    }
    let (mut app, intents) = opened(Vim, (132, 36));
    press(&mut app, "h s");
    assert_eq!(
        sent(&intents),
        [stop("s1", "t0")],
        "the conversation's keys"
    );
}

/// Esc on the docked subagent view closes it and puts the right pane back as it was.
#[test]
fn esc_closes_the_docked_subagent_view() {
    for (set, back, open) in [
        (Regular, "esc", "ctrl-up up enter"),
        (Vim, "esc", "j enter"),
        (Emacs, "ctrl-g", "ctrl-up up enter"),
    ] {
        let (mut app, _intents) = with_subagents();
        app.keymap = Keymap::new(set);
        press(&mut app, "ctrl-up up enter");
        assert!(right_is_shown(&app), "{set:?}");
        press(&mut app, back);
        assert_eq!(app.subagent, None, "{set:?}");
        assert!(!right_is_shown(&app), "{set:?}: hidden, as it was");
        assert_eq!((app.view, app.focus), (View::Diff, Pane::Agent), "{set:?}");

        app.run_effect(Effect::ShowSidebar(View::Workflows));
        press(&mut app, open);
        assert_eq!(app.view, View::Subagent, "{set:?}");
        press(&mut app, back);
        assert!(right_is_shown(&app), "{set:?}: shown, as it was");
        let shown = (app.view, app.focus, app.subagent.as_ref());
        assert_eq!(shown, (View::Workflows, Pane::Agent, None), "{set:?}");
    }
}

/// From the bottom, as the tab scrolls its conversation, docked or as a layer.
#[test]
fn the_sidebar_scrolls_its_subagent() {
    let scroll = |app: &App| app.subagent.as_ref().map(|shown| shown.scroll);
    for (set, up, down) in [
        (Regular, "up", "down"),
        (Vim, "k", "j"),
        (Emacs, "ctrl-p", "ctrl-n"),
    ] {
        let (mut app, _intents) = with_subagents();
        app.keymap = Keymap::new(set);
        press(&mut app, "ctrl-up up enter");
        app.apply(Update::Opened {
            session: "c1".to_string(),
            lines: numbered(100),
        });
        assert!(find(&right_pane(&app), "message 99").is_some(), "{set:?}");
        press(&mut app, up);
        assert_eq!(scroll(&app), Some(1), "{set:?}");
        assert_eq!(find(&right_pane(&app), "message 99"), None, "{set:?}");
        press(&mut app, down);
        assert_eq!(scroll(&app), Some(0), "{set:?}");
        press(&mut app, "pgup");
        assert!(scroll(&app) > Some(1), "{set:?}");
        press(&mut app, "pgdn");
        assert_eq!(scroll(&app), Some(0), "{set:?}");
    }

    let (mut app, _intents) = with_subagents();
    app.handle(Event::Resize(70, 24));
    press(&mut app, "ctrl-up up enter");
    app.apply(Update::Opened {
        session: "c1".to_string(),
        lines: numbered(100),
    });
    press(&mut app, "k");
    assert_eq!(scroll(&app), Some(1));
    press(&mut app, "pgup");
    assert!(scroll(&app) > Some(1));
    assert!(find(&screen(&app), "esc close   j/k scroll").is_some());
}

/// A subagent shows only beside the tab it was opened from, while its parent is that tab's.
#[test]
fn leaving_or_clearing_the_tab_drops_its_subagent() {
    let mut app = session_app();
    press(&mut app, "j enter");
    assert_eq!(app.view, View::Subagent);
    enter_on_session(&mut app, "flaky");
    assert_eq!((app.active, app.subagent.as_ref()), (1, None));
    assert_eq!(app.view, View::Diff);

    press(&mut app, "g T shift-f6 j enter");
    assert_eq!(app.view, View::Subagent);
    press(&mut app, "i");
    type_text(&mut app, "/clear");
    press(&mut app, "enter");
    assert_eq!(app.subagent, None);
    assert_eq!(app.view, View::Diff);
}

/// Rows change live, so a selection follows its row rather than its position.
#[test]
fn a_running_selection_follows_its_row() {
    let (mut app, _intents) = with_subagents();
    let researcher = subagent("researcher", RunState::Working, "c1");
    let triage = subagent("triage", RunState::Done, "c2");
    let scout = subagent("scout", RunState::Working, "c0");
    press(&mut app, "ctrl-up");
    assert_eq!(app.tabs[0].running_sel, Some(1));
    let rows = vec![scout.clone(), researcher.clone(), triage.clone()];
    app.apply(running("s1", rows));
    assert_eq!(app.tabs[0].running_sel, Some(2), "still triage");
}

#[test]
fn running_rows_follow_their_update() {
    let (mut app, _intents) = with_subagents();
    app.apply(running(
        "s1",
        vec![
            subagent("researcher", RunState::Working, "c1"),
            subagent("triage", RunState::Done, "c2"),
            subagent("scout", RunState::Failed, "c3"),
        ],
    ));
    let s = screen(&app);
    let drawn = buffer(&app);
    for (text, color) in [
        ("researcher  researcher job", theme::FAINT),
        ("1 finished", theme::SUBTLE),
        ("scout       scout job", theme::DEL),
    ] {
        let (row, column) = find(&s, text).expect(text);
        assert_eq!(drawn[(column - 2, row)].fg, color, "{text}");
    }

    press(&mut app, "ctrl-up");
    assert_eq!(app.tabs[0].running_sel, Some(2));
    app.apply(running(
        "s1",
        vec![subagent("researcher", RunState::Done, "c1")],
    ));
    assert_eq!(app.tabs[0].running_sel, Some(0));
    app.apply(running("s1", Vec::new()));
    assert_eq!(app.tabs[0].running_sel, None);
    assert!(app.tabs[0].running.is_empty());
}

/// Researcher works, triage and auditor are done, and scout failed.
fn mixed_workers() -> Vec<Running> {
    vec![
        subagent("researcher", RunState::Working, "c1"),
        subagent("triage", RunState::Done, "c2"),
        subagent("scout", RunState::Failed, "c3"),
        subagent("auditor", RunState::Done, "c4"),
    ]
}

#[test]
fn done_workers_fold_into_one_finished_row() {
    let (mut app, _intents) = with_subagents();
    app.apply(running("s1", mixed_workers()));
    assert_eq!(app.tabs[0].strip_len(), 3);
    let (s, drawn) = (screen(&app), buffer(&app));
    let heads = [
        "researcher  researcher job",
        "scout       scout job",
        "✓ 2 finished",
    ];
    let rows = heads.map(|head| find(&s, head).expect(head).0);
    assert!(rows.windows(2).all(|two| two[1] == two[0] + 1), "{rows:?}");
    for gone in ["triage", "auditor"] {
        assert_eq!(find(&s, gone), None, "{gone}");
    }
    let (y, x) = find(&s, "✓ 2 finished").unwrap();
    for x in (x..).take("✓ 2 finished".chars().count()) {
        assert_eq!(drawn[(x, y)].fg, theme::SUBTLE, "{x}");
    }
    press(&mut app, "ctrl-up");
    assert!(matches!(
        app.tabs[0].selected_row(),
        Some(StripRow::Finished(_))
    ));
}

/// The strip sizes the conversation and the box by the rows it draws, not the rows told.
#[test]
fn the_strip_takes_only_its_drawn_rows() {
    for (w, h) in [(40, 16), (120, 40)] {
        let (mut app, _intents) = crate::testing::connected(Regular, w, h);
        app.tabs[0].session = Some("s1".to_string());
        app.apply(Update::Prompts {
            session: "s1".to_string(),
            prompts: vec![crate::testing::entry("q", "ask").prompt],
        });
        let pane = app.panes().expect("a shell").agent;
        let bare = app.conversation_rect(pane).height;
        app.apply(running("s1", mixed_workers()));
        assert!(app.panel_shown(), "{w}x{h}");
        assert!(app.message_rows(pane) >= 1, "{w}x{h}");
        let taken = bare - app.conversation_rect(pane).height;
        assert_eq!(taken, bare.min(3), "{w}x{h}");
    }
}

/// A selected worker that finishes hands the selection to the Finished row, never to the row
/// that moved into its place.
#[test]
fn a_selected_worker_that_finishes_selects_the_finished_row() {
    let (mut app, _intents) = with_subagents();
    let researcher = subagent("researcher", RunState::Working, "c1");
    let scout = subagent("scout", RunState::Working, "c0");
    let triage = subagent("triage", RunState::Done, "c2");
    let rows = vec![researcher.clone(), scout.clone(), triage.clone()];
    app.apply(running("s1", rows));
    press(&mut app, "ctrl-up up up");
    assert_eq!(app.tabs[0].running_sel, Some(0));
    let researcher = Running {
        state: RunState::Done,
        ..researcher
    };
    app.apply(running("s1", vec![researcher, scout, triage]));
    assert!(matches!(
        app.tabs[0].selected_row(),
        Some(StripRow::Finished(_))
    ));
    assert_eq!(app.tabs[0].running_sel, Some(1));
    app.apply(running("s1", Vec::new()));
    assert_eq!(app.tabs[0].running_sel, None);
}

/// Researcher works and scout failed.
fn a_failure() -> (App, std::sync::mpsc::Receiver<Intent>) {
    let (mut app, intents) = with_subagents();
    let rows = vec![
        subagent("researcher", RunState::Working, "c1"),
        subagent("scout", RunState::Failed, "c3"),
    ];
    app.apply(running("s1", rows));
    (app, intents)
}

fn asked_rows(app: &App) -> Vec<(String, Tone)> {
    let rows = app.menu_rows(MenuId::Ask).0;
    rows.iter()
        .map(|row| (row.text.to_string(), row.tone))
        .collect()
}

fn asked_selected(app: &App) -> String {
    let top = app.layers.last().expect("the question");
    asked_rows(app)[top.selected].0.clone()
}

fn sessions_opened(intents: &std::sync::mpsc::Receiver<Intent>) -> Vec<String> {
    let sessions = sent(intents).into_iter().filter_map(|intent| match intent {
        Intent::Open { session, .. } => Some(session),
        _ => None,
    });
    sessions.collect()
}

#[test]
fn enter_on_a_failed_worker_offers_open_and_dismiss() {
    let (mut app, intents) = a_failure();
    press(&mut app, "ctrl-up enter");
    assert_eq!(kinds(&app).last(), Some(&LayerKind::Menu(MenuId::Ask)));
    assert_eq!(app.menu_title(MenuId::Ask), "scout · scout job");
    let plain = |text: &str| (text.to_string(), Tone::Plain);
    assert_eq!(asked_rows(&app), [plain(" open"), plain(" dismiss")]);

    press(&mut app, "enter");
    assert_eq!(sessions_opened(&intents), ["c3"]);
    assert_eq!(app.view, View::Subagent);
    let s = screen(&app);
    assert!(find(&s, "researcher  researcher job").is_some());
    assert_eq!(find(&s, "scout       scout job"), None);
    assert!(find(&s, "✓ 1 finished").is_some());
}

/// The dismissed row is above a live one, so a selection kept by position would land on the live
/// row instead of the Finished row.
#[test]
fn dismiss_folds_the_failed_worker() {
    let (mut app, intents) = with_subagents();
    let rows = vec![
        subagent("scout", RunState::Failed, "c3"),
        subagent("researcher", RunState::Working, "c1"),
    ];
    app.apply(running("s1", rows));
    press(&mut app, "ctrl-up up enter down enter");
    assert_eq!(sessions_opened(&intents), Vec::<String>::new());
    let s = screen(&app);
    assert_eq!(find(&s, "scout       scout job"), None);
    assert!(find(&s, "✓ 1 finished").is_some());
    assert!(matches!(
        app.tabs[0].selected_row(),
        Some(StripRow::Finished(_))
    ));
}

#[test]
fn enter_on_the_finished_row_lists_folded_workers_and_opens_one() {
    let (mut app, intents) = with_subagents();
    let triage = Running {
        status: "done 6m".into(),
        ..subagent("triage", RunState::Done, "c2")
    };
    let scout = Running {
        status: "stopped".into(),
        ..subagent("scout", RunState::Failed, "c3")
    };
    app.tabs[0].settled.insert("c3".to_string());
    app.apply(running("s1", vec![triage, scout]));
    press(&mut app, "ctrl-up enter");
    assert_eq!(app.menu_title(MenuId::Ask), "Finished");
    assert_eq!(
        asked_rows(&app),
        [
            (" ✓ triage  triage job  done 6m".to_string(), Tone::Label),
            (" ✗ scout  scout job  stopped".to_string(), Tone::Del),
        ]
    );
    press(&mut app, "down enter");
    assert_eq!(sessions_opened(&intents), ["c3"]);
}

/// A long task never wraps a folded worker onto a second stop of the Finished menu.
#[test]
fn the_finished_menu_keeps_each_worker_on_one_line() {
    let job = "Read the gate output and summarise the failing checks";
    for (w, h) in [(132, 36), (80, 24), (40, 16)] {
        let (mut app, _intents) = with_subagents();
        app.handle(Event::Resize(w, h));
        let long = |name: &str, state, session: &str, status: &str| Running {
            job: job.to_string(),
            status: status.to_string(),
            ..subagent(name, state, session)
        };
        app.tabs[0].settled.insert("c3".to_string());
        app.apply(running(
            "s1",
            vec![
                long("researcher", RunState::Done, "c2", "done 6m 12s"),
                long("scout", RunState::Failed, "c3", "stopped: timed out"),
            ],
        ));
        press(&mut app, "ctrl-up enter");
        let rows = asked_rows(&app);
        assert_eq!(rows.len(), 2, "{w}x{h}: {rows:?}");
        assert!(rows[0].0.starts_with(" ✓ researcher"), "{w}x{h}: {rows:?}");
        assert!(
            rows[1].0.ends_with("stopped: timed out"),
            "{w}x{h}: {rows:?}"
        );
    }
}

#[test]
fn a_tap_on_a_strip_row_opens_its_menu() {
    let (mut app, _intents) = with_subagents();
    app.apply(running(
        "s1",
        vec![
            subagent("researcher", RunState::Working, "c1"),
            subagent("triage", RunState::Done, "c2"),
            subagent("scout", RunState::Failed, "c3"),
        ],
    ));
    click_text(&mut app, "scout       scout job");
    assert_eq!(kinds(&app).last(), Some(&LayerKind::Menu(MenuId::Ask)));
    assert_eq!(app.menu_title(MenuId::Ask), "scout · scout job");
    press(&mut app, "esc");
    click_text(&mut app, "1 finished");
    assert_eq!(kinds(&app).last(), Some(&LayerKind::Menu(MenuId::Ask)));
    assert_eq!(app.menu_title(MenuId::Ask), "Finished");
}

/// A row menu moves and closes in each set while a turn runs, and closing it stops nothing.
#[test]
fn the_row_menus_work_in_every_set() {
    let sets = [
        (Regular, "ctrl-up enter", "down", "up", "esc"),
        (Vim, "esc j j enter", "j", "k", "esc"),
        (Emacs, "ctrl-up enter", "ctrl-n", "ctrl-p", "ctrl-g"),
    ];
    for (set, open, down, up, close) in sets {
        let (mut app, intents) = a_failure();
        app.keymap = Keymap::new(set);
        app.apply(turn("t0"));
        press(&mut app, open);
        assert!(
            set != Vim || app.mode == Mode::Normal,
            "Vim's esc stops a turn only in Normal"
        );
        assert_eq!(asked_selected(&app), " open", "{set:?}");
        press(&mut app, down);
        assert_eq!(asked_selected(&app), " dismiss", "{set:?}");
        press(&mut app, up);
        assert_eq!(asked_selected(&app), " open", "{set:?}");
        press(&mut app, close);
        assert!(kinds(&app).is_empty(), "{set:?}");
        let stops = sent(&intents)
            .into_iter()
            .filter(|intent| matches!(intent, Intent::Interrupt { .. }))
            .count();
        assert_eq!(stops, 0, "{set:?}");
    }
}

/// A row menu's act names its worker, so rows that move under it do not change what it does.
#[test]
fn a_dismiss_acts_on_its_worker_after_the_rows_change() {
    let (mut app, _intents) = a_failure();
    press(&mut app, "ctrl-up enter down");
    let rows = vec![
        subagent("fresh", RunState::Working, "c5"),
        subagent("researcher", RunState::Working, "c1"),
        subagent("scout", RunState::Failed, "c3"),
    ];
    app.apply(running("s1", rows));
    assert_eq!(app.tabs[0].running_sel, Some(2), "scout moved down a row");
    press(&mut app, "enter");
    assert!(app.tabs[0].settled.contains("c3"));
    assert!(find(&screen(&app), "fresh       fresh job").is_some());
    assert_eq!(find(&screen(&app), "scout       scout job"), None);
}

#[test]
fn a_settled_failure_that_reruns_shows_again() {
    let (mut app, _intents) = a_failure();
    press(&mut app, "ctrl-up enter down enter");
    assert!(app.tabs[0].settled.contains("c3"));
    let scout = |state| vec![subagent("scout", state, "c3")];
    app.apply(running("s1", scout(RunState::Working)));
    assert!(!app.tabs[0].settled.contains("c3"));
    app.apply(running("s1", scout(RunState::Failed)));
    assert!(find(&screen(&app), "scout       scout job").is_some());
    assert_eq!(app.tabs[0].strip_len(), 1);
}

#[test]
fn selected_strip_rows_hint_their_enter() {
    for set in [Regular, Vim, Emacs] {
        let (mut app, _intents) = with_subagents();
        app.keymap = Keymap::new(set);
        app.apply(running(
            "s1",
            vec![
                subagent("researcher", RunState::Working, "c1"),
                subagent("scout", RunState::Failed, "c3"),
                subagent("triage", RunState::Done, "c2"),
            ],
        ));
        let steps = [
            ("ctrl-up", "enter list"),
            ("up", "enter open, dismiss"),
            ("up", "enter open"),
        ];
        for (key, hint) in steps {
            press(&mut app, key);
            let status = status_row(&app);
            assert!(status.contains(&format!("{hint}   ")), "{set:?}: {status}");
        }
    }
}

#[test]
fn jobs_never_fold() {
    let (mut app, _intents) = with_subagents();
    let job = Running {
        opens: Opens::Workflow("sample:nightly".to_string()),
        ..subagent("nightly", RunState::Done, "c9")
    };
    app.apply(running("s1", vec![job]));
    assert_eq!(app.tabs[0].strip_len(), 1);
    assert!(matches!(app.tabs[0].strip()[0], StripRow::Running(_)));
    assert!(find(&screen(&app), "nightly     nightly job").is_some());
}

#[test]
fn ctrl_up_from_the_box_selects_the_last_running_row() {
    for set in [Regular, Vim, Emacs] {
        for up in ["ctrl-up", "alt-up"] {
            let (mut app, _intents) = crate::testing::connected(set, 120, 40);
            app.tabs[0].session = Some("s1".to_string());
            app.tabs[0].running = crate::sample::running().into_iter().take(2).collect();
            type_text(&mut app, "draft");
            press(&mut app, up);
            assert_eq!(app.tabs[0].running_sel, Some(1), "{set:?} {up}");
            press(&mut app, up);
            assert_eq!(app.tabs[0].running_sel, Some(0), "{set:?} {up}");
            press(&mut app, up);
            assert_eq!(app.tabs[0].running_sel, None, "{set:?} {up}");
            assert_eq!(app.focus, Pane::Agent, "{set:?} {up}");

            prompted(&mut app, gate());
            press(&mut app, &format!("{up} {up} {up}"));
            assert_eq!(app.focus, Pane::Panel, "{set:?} {up}");
            assert_eq!(app.tabs[0].input.text(), "draft", "{set:?} {up}");
        }
    }
}

#[test]
fn up_from_an_empty_box_no_longer_selects_the_strip() {
    for set in [Regular, Vim, Emacs] {
        let mut app = App::new(set, 120, 40);
        app.tabs[0].running = crate::sample::running();
        press(&mut app, "up");
        assert_eq!(app.tabs[0].running_sel, None, "{set:?}");
    }
}

#[test]
fn the_strip_hint_names_ctrl_up() {
    let mut app = App::new(Regular, 120, 40);
    app.tabs[0].running = crate::sample::running();
    assert!(find(&screen(&app), "ctrl-↑ select").is_some());
}

/// Your messages `texts`, oldest first, each with a reply.
fn you_said(texts: &[&str]) -> Vec<ChatLine> {
    let lines = texts.iter().enumerate().flat_map(|(n, text)| {
        let you = said(text, Tone::You, &format!("m{n}"));
        let reply = said(&format!("reply {n}"), Tone::Plain, &format!("r{n}"));
        [you, blank(), reply, blank()]
    });
    lines.collect()
}

/// An app whose tab said `one` then `two`, with `draft` in the box.
fn walking(set: KeySet) -> App {
    let mut app = App::new(set, 120, 40);
    app.tabs[0].lines = you_said(&["one", "two"]);
    type_text(&mut app, "draft");
    app
}

fn boxed(app: &App) -> (String, usize) {
    (app.tabs[0].input.text(), app.tabs[0].input.row())
}

#[test]
fn up_on_the_top_line_recalls_the_last_message() {
    for set in [Regular, Vim, Emacs] {
        let mut app = walking(set);
        let walked: Vec<String> = ["up", "up", "up", "down", "down", "down"]
            .into_iter()
            .map(|key| {
                press(&mut app, key);
                app.tabs[0].input.text()
            })
            .collect();
        assert_eq!(
            walked,
            ["two", "one", "one", "two", "draft", "draft"],
            "{set:?}"
        );
    }
}

#[test]
fn up_inside_a_multiline_box_moves_the_cursor() {
    let mut app = App::new(Regular, 120, 40);
    app.tabs[0].lines = you_said(&["one", "two"]);
    type_text(&mut app, "a");
    press(&mut app, "shift-enter");
    type_text(&mut app, "b");
    press(&mut app, "up");
    assert_eq!(boxed(&app), ("a\nb".to_string(), 0));
    press(&mut app, "up");
    assert_eq!(app.tabs[0].input.text(), "two");
    press(&mut app, "down");
    assert_eq!(boxed(&app), ("a\nb".to_string(), 0));
}

#[test]
fn a_recalled_multiline_message_keeps_walking() {
    let mut app = App::new(Regular, 120, 40);
    app.tabs[0].lines = you_said(&["one", "x\ny", "two"]);
    press(&mut app, "up up");
    assert_eq!(boxed(&app), ("x\ny".to_string(), 0));
    press(&mut app, "up");
    assert_eq!(app.tabs[0].input.text(), "one");
    press(&mut app, "down");
    assert_eq!(
        boxed(&app),
        ("x\ny".to_string(), 1),
        "forward lands on the last line"
    );
    press(&mut app, "down");
    assert_eq!(app.tabs[0].input.text(), "two");
}

#[test]
fn up_in_the_box_never_scrolls_the_conversation() {
    for (set, up, down) in [
        (Regular, "up", "down"),
        (Vim, "up", "down"),
        (Emacs, "ctrl-p", "ctrl-n"),
    ] {
        let mut app = App::new(set, 120, 40);
        app.tabs[0].lines = numbered(80);
        press(&mut app, &format!("{up} {up} {down}"));
        assert_eq!(app.tabs[0].scroll, 0, "{set:?}");
        assert!(app.tabs[0].input.is_empty(), "{set:?}");
        press(&mut app, "pgup");
        assert!(app.tabs[0].scroll > 0, "{set:?}");
    }
}

#[test]
fn typing_ends_the_walk() {
    let mut app = walking(Regular);
    press(&mut app, "up");
    type_text(&mut app, "!");
    press(&mut app, "up up down");
    assert_eq!(app.tabs[0].input.text(), "two!");
    press(&mut app, "esc");
    assert_eq!(
        app.tabs[0].input.text(),
        "draft",
        "esc still returns the draft"
    );
}

#[test]
fn enter_sends_a_recalled_copy_and_the_draft_returns() {
    let (mut app, intended) = crate::testing::connected(Regular, 120, 40);
    app.agents = crate::sample::agents();
    app.tabs[0].session = Some("s1".to_string());
    app.tabs[0].lines = you_said(&["one", "two"]);
    type_text(&mut app, "draft");
    press(&mut app, "up up enter");
    let sends = sent(&intended);
    assert!(
        matches!(&sends[..], [Intent::Send { text, .. }] if text == "one"),
        "{sends:?}"
    );
    assert_eq!(app.tabs[0].input.text(), "draft");
    press(&mut app, "up");
    assert_eq!(
        app.tabs[0].input.text(),
        "one",
        "the copy sent is the newest"
    );
}

#[test]
fn esc_during_a_walk_never_stops_the_turn() {
    for (set, esc, stop) in [
        (Regular, "esc", "esc"),
        (Vim, "esc esc", "esc"),
        (Emacs, "ctrl-g", "ctrl-g"),
    ] {
        let (mut app, intended) = running_turn(set);
        app.tabs[0].lines = you_said(&["one", "two"]);
        type_text(&mut app, "draft");
        press(&mut app, "up");
        crate::testing::drain(&intended);
        press(&mut app, esc);
        assert!(sent(&intended).is_empty(), "{set:?}");
        assert_eq!(app.tabs[0].input.text(), "draft", "{set:?}");
        press(&mut app, stop);
        assert_eq!(sent(&intended), [interrupted(&app)], "{set:?}");
    }
}

#[test]
fn the_walk_follows_the_top_line_rule_in_every_set() {
    let mut app = walking(Emacs);
    press(&mut app, "ctrl-p ctrl-p ctrl-n");
    assert_eq!(app.tabs[0].input.text(), "two");

    let mut app = App::new(Vim, 120, 40);
    app.tabs[0].lines = [numbered(80), you_said(&["one", "two"])].concat();
    press(&mut app, "esc k");
    assert_eq!(app.tabs[0].scroll, 1, "vim normal k scrolls");
    assert!(app.tabs[0].input.is_empty());
}

#[test]
fn an_agents_own_reply_has_no_mark() {
    let s = screen(&session_app());
    assert_eq!(find(&s, "◆ Moving"), None);
    assert!(find(&s, "Moving them").is_some());
}

#[test]
fn enter_on_a_workflow_row_opens_workflows_on_that_row() {
    let mut app = session_app();
    press(&mut app, "j j j enter");
    assert!(right_is_shown(&app));
    assert_eq!(app.view, View::Workflows);
    assert_eq!(app.tabs[0].running_sel, None);
    assert_eq!(app.focus, Pane::Sidebar);
    assert_eq!(app.tabs[0].agent, "Engineer");

    let mut narrow = App::new(Vim, 70, 24);
    narrow.open_session(session_row("pack registry"));
    press(&mut narrow, "shift-f6 j j j enter");
    assert_eq!(
        narrow.layers.last().map(|top| top.kind),
        Some(LayerKind::Sidebar)
    );
    assert_eq!(narrow.view, View::Workflows);
    assert_eq!(narrow.tabs[0].running_sel, None);
}

#[test]
fn the_card_lists_each_file_with_counts() {
    let app = session_app();
    let rows = app.conversation_rows(80);
    let shown = [
        "M cli/args.rs   +3 -3",
        "M cli/mod.rs    +2 -1",
        "A shell/mod.rs  +3",
    ];
    for (file, shown) in shown.into_iter().enumerate() {
        let (card, _) = rows
            .iter()
            .find(|(_, tone)| *tone == Tone::File(file))
            .expect("a row per file");
        let row = app
            .view_rows(View::Diff)
            .into_iter()
            .find(|row| row.action == RowAction::OpenDiff(file))
            .expect("the same file in the Diff view");
        assert_eq!(card.trim(), shown);
        assert_eq!(row.text.trim(), shown);
    }
}

#[test]
fn file_rows_read_as_links() {
    let app = session_app();
    let (row, column) = find(&screen(&app), "M cli/args.rs").expect("the card");
    assert_eq!(buffer(&app)[(column, row)].fg, theme::DEFAULT);
}

#[test]
fn show_file_opens_the_pane_on_that_diff_and_keeps_focus() {
    let mut app = session_app();
    app.show_file(1);
    assert!(right_is_shown(&app));
    assert_eq!(app.view, View::Diff);
    assert_eq!(app.diff, Some(1));
    assert_eq!(app.focus, Pane::Agent);
    let selected = app.view_sel[View::Diff as usize];
    assert_eq!(
        app.view_rows(View::Diff)[selected].action,
        RowAction::OpenDiff(1)
    );

    let mut narrow = App::new(Vim, 70, 24);
    narrow.open_session(session_row("pack registry"));
    narrow.show_file(2);
    assert_eq!(
        narrow.layers.last().map(|top| top.kind),
        Some(LayerKind::Sidebar)
    );
    assert_eq!(narrow.diff, Some(2));
    press(&mut narrow, "esc");
    assert_eq!(narrow.diff, None, "back returns to the file list first");
}

#[test]
fn emacs_reaches_rows_and_ctrl_g_backs_out() {
    let mut app = App::new(Emacs, 132, 36);
    enter_on_session(&mut app, "pack registry");
    press(&mut app, "ctrl-up");
    assert_eq!(app.tabs[0].running_sel, Some(3));
    press(&mut app, "ctrl-p ctrl-p ctrl-p ctrl-p ctrl-p");
    assert_eq!(
        app.tabs[0].running_sel,
        Some(0),
        "emacs stays on the top row"
    );
    press(&mut app, "ctrl-g");
    assert_eq!(app.tabs[0].running_sel, None);
    press(&mut app, "ctrl-up ctrl-n");
    assert_eq!(
        app.tabs[0].running_sel, None,
        "down past the end is the box"
    );
}

#[test]
fn opening_a_subagent_clears_a_search() {
    let mut app = session_app();
    press(&mut app, "/");
    type_text(&mut app, "Moving");
    press(&mut app, "enter ctrl-w j enter");
    assert!(app.search.is_none());
    assert_eq!(app.view, View::Subagent);
}

#[test]
fn rows_draw_at_every_breakpoint() {
    for (width, height) in [
        (168, 45),
        (132, 36),
        (104, 30),
        (90, 24),
        (70, 24),
        (60, 16),
    ] {
        let mut app = App::new(Vim, width, height);
        app.open_session(session_row("pack registry"));
        app.tabs[app.active].prompts.clear();
        let s = screen(&app);
        assert!(find(&s, "change unit cli ux").is_some(), "{width}x{height}");
        assert!(find(&s, "reading crates").is_some(), "{width}x{height}");
    }
}

#[test]
fn the_hint_names_the_way_in() {
    let mut app = session_app();
    assert!(find(&screen(&app), "j select").is_some());
    press(&mut app, "i");
    assert!(find(&screen(&app), "ctrl-↑ select").is_some());
    type_text(&mut app, "x");
    assert_eq!(find(&screen(&app), "ctrl-↑ select"), None);
    press(&mut app, "bs ctrl-up");
    assert_eq!(find(&screen(&app), "select"), None);
    let mut narrow = App::new(Vim, 60, 16);
    narrow.open_session(session_row("pack registry"));
    assert_eq!(find(&screen(&narrow), "select"), None);
}

#[test]
fn short_keys_move_focus_and_toggle() {
    let mut app = with_right_pane(App::new(Vim, 132, 36));
    press(&mut app, "esc h");
    assert_eq!(app.focus, Pane::Sessions);
    press(&mut app, "l l");
    assert_eq!(app.focus, Pane::Sidebar);
    press(&mut app, "h");
    assert_eq!(app.focus, Pane::Agent);
    press(&mut app, "[ ]");
    assert_eq!(
        (app.wanted().sessions, app.wanted().sidebar),
        (false, false)
    );
    press(&mut app, "[ ]");
    assert_eq!((app.wanted().sessions, app.wanted().sidebar), (true, true));
}

#[test]
fn short_keys_are_text_while_typing() {
    for set in [Vim, Emacs] {
        let mut app = with_right_pane(App::new(set, 132, 36));
        type_text(&mut app, "hl[]");
        assert_eq!(app.tabs[0].input.text(), "hl[]");
        assert_eq!(app.focus, Pane::Agent);
        assert!(app.wanted().sidebar);
    }
}

#[test]
fn bracket_closes_the_floating_sidebar() {
    let mut app = App::new(Vim, 70, 24);
    press(&mut app, "esc ]");
    assert_eq!(
        app.layers.last().map(|top| top.kind),
        Some(LayerKind::Sidebar)
    );
    press(&mut app, "]");
    assert!(app.layers.is_empty());
    press(&mut app, "[");
    assert_eq!(
        app.layers.last().map(|top| top.kind),
        Some(LayerKind::Sessions)
    );
    press(&mut app, "[");
    assert!(app.layers.is_empty());
}

#[test]
fn ctrl_p_opens_the_bar_from_normal_and_input() {
    for keys in ["ctrl-p", "esc ctrl-p"] {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, keys);
        assert_eq!(app.layers.last().map(|top| top.kind), Some(LayerKind::Jump));
    }
}

#[test]
fn ctrl_p_moves_up_inside_the_slash_list() {
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "/");
    press(&mut app, "down ctrl-p");
    assert_eq!(app.slash, Some(0));
    assert!(app.layers.is_empty());
}

#[test]
fn ctrl_p_still_moves_up_in_emacs() {
    let mut app = App::new(Emacs, 132, 36);
    app.tabs[0].lines = you_said(&["one", "two"]);
    press(&mut app, "ctrl-p");
    assert!(app.layers.is_empty());
    assert_eq!(app.tabs[0].input.text(), "two");
}

#[test]
fn the_keys_overlay_shows_the_short_keys() {
    let mut app = App::new(Vim, 132, 36);
    press(&mut app, "esc ?");
    let s = screen(&app);
    for text in [
        "h / l, ctrl-w h/j/k/l",
        "[ or ctrl-w [",
        "] or ctrl-w ]",
        ": / ctrl-p",
    ] {
        assert!(find(&s, text).is_some(), "{text}");
    }
}

fn right_is_shown(app: &App) -> bool {
    !matches!(app.panes().map(|panes| panes.right), Some(Right::None))
}

#[test]
fn the_right_pane_starts_closed_at_every_width() {
    for (width, height) in [
        (168, 45),
        (132, 36),
        (120, 30),
        (104, 30),
        (90, 24),
        (70, 24),
    ] {
        let app = App::new(Vim, width, height);
        assert!(!right_is_shown(&app), "{width}");
        let s = screen(&app);
        assert_eq!(find(&s, "Workflows"), None, "{width}");
        assert_eq!(find(&s, "+58"), None, "{width}");
    }
}

#[test]
fn the_agent_pane_takes_the_room_of_a_closed_right_pane() {
    let app = App::new(Vim, 132, 36);
    let panes = app.panes().expect("panes");
    assert_eq!((panes.agent.x, panes.agent.width), (28, 102));
}

#[test]
fn each_tab_remembers_its_right_pane() {
    let mut app = App::new(Vim, 132, 36);
    enter_on_session(&mut app, "pack registry");
    press(&mut app, "]");
    assert!(right_is_shown(&app));
    enter_on_session(&mut app, "flaky");
    assert_eq!(app.active, 1);
    assert!(!right_is_shown(&app), "a new tab starts closed");
    app.activate_tab(0);
    assert!(right_is_shown(&app), "the first tab kept it open");
    app.activate_tab(1);
    assert!(!right_is_shown(&app), "the second tab kept it closed");
}

#[test]
fn switching_tabs_closes_a_diff_and_moves_focus_from_the_pane() {
    let mut app = App::new(Vim, 132, 36);
    enter_on_session(&mut app, "pack registry");
    enter_on_session(&mut app, "flaky");
    app.activate_tab(0);
    press(&mut app, "] l");
    assert_eq!(app.focus, Pane::Sidebar);
    press(&mut app, "enter");
    assert!(app.diff.is_some());
    app.activate_tab(1);
    assert_eq!(app.diff, None);
    assert_eq!(app.focus, Pane::Panel, "the tab's gate, over an empty box");
}

#[test]
fn slash_diff_opens_the_diff_view_on_the_session() {
    let mut app = App::new(Vim, 132, 36);
    app.scope = Scope::Tree;
    type_text(&mut app, "/diff");
    press(&mut app, "enter");
    assert!(right_is_shown(&app));
    assert_eq!(app.view, View::Diff);
    assert_eq!(app.scope, Scope::Session);
    let s = screen(&app);
    assert_eq!(find(&s, "Diff"), Some((1, 100)));
    let scopes: String = s[3].chars().skip(100).collect();
    assert!(scopes.starts_with("session   working tree "), "{scopes}");
    let buf = buffer(&app);
    assert_eq!(buf[(100, 3)].fg, theme::HEADING);
    assert_eq!(buf[(110, 3)].fg, theme::SECONDARY);

    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "/changes");
    assert!(
        app.slash_matches().is_empty(),
        "changes is only a bar alias"
    );
}

#[test]
fn the_bar_finds_the_working_tree_by_git() {
    let mut app = App::new(Vim, 132, 36);
    press(&mut app, "esc :");
    type_text(&mut app, "git");
    press(&mut app, "enter");
    assert_eq!(app.view, View::Diff);
    assert_eq!(app.scope, Scope::Tree);
}

#[test]
fn slash_diff_and_workflows_open_the_pane() {
    for (name, view) in [("diff", View::Diff), ("workflows", View::Workflows)] {
        let mut app = App::new(Vim, 132, 36);
        type_text(&mut app, &format!("/{name}"));
        press(&mut app, "enter");
        assert!(right_is_shown(&app), "{name}");
        assert_eq!(app.view, view);

        let mut narrow = App::new(Vim, 70, 24);
        type_text(&mut narrow, &format!("/{name}"));
        press(&mut narrow, "enter");
        assert_eq!(
            narrow.layers.last().map(|top| top.kind),
            Some(LayerKind::Sidebar)
        );
    }
}

#[test]
fn the_bar_finds_the_diff_view_by_changes() {
    let mut app = App::new(Vim, 132, 36);
    press(&mut app, "esc :");
    type_text(&mut app, "changes");
    press(&mut app, "enter");
    assert!(right_is_shown(&app));
    assert_eq!(app.view, View::Diff);
}

#[test]
fn emacs_up_in_a_list_moves_the_list_not_the_rows() {
    let mut app = App::new(Emacs, 132, 36);
    enter_on_session(&mut app, "pack registry");
    press(&mut app, "ctrl-x o ctrl-x o");
    assert_eq!(app.focus, Pane::Sessions);
    let before = app.sessions_sel;
    press(&mut app, "up");
    assert_eq!(app.tabs[0].running_sel, None);
    assert_ne!(app.sessions_sel, before);

    let mut app = App::new(Emacs, 132, 36);
    enter_on_session(&mut app, "pack registry");
    press(&mut app, "ctrl-x ] ctrl-x o ctrl-x o");
    assert_eq!(app.focus, Pane::Sidebar);
    let before = app.view_sel[View::Diff as usize];
    press(&mut app, "ctrl-n ctrl-p");
    assert_eq!(app.tabs[0].running_sel, None);
    assert_eq!(app.view_sel[View::Diff as usize], before);
}

#[test]
fn the_hint_shows_only_where_its_key_works() {
    let mut app = session_app();
    press(&mut app, "h");
    assert_eq!(find(&screen(&app), "select"), None, "sessions focused");
    press(&mut app, "l");
    app.tabs[0].lines = numbered(100);
    press(&mut app, "k");
    assert_eq!(find(&screen(&app), "select"), None, "scrolled up");
    press(&mut app, "j");
    assert!(find(&screen(&app), "j select").is_some());
}

#[test]
fn clear_on_a_session_tab_shows_a_fresh_tab() {
    for (width, height) in [(132, 36), (60, 16)] {
        let mut app = App::new(Vim, width, height);
        app.open_session(session_row("pack registry"));
        app.run_effect(Effect::ClearTab);
        let s = screen(&app);
        assert!(shows_words(&s, "YOUR AGENTS"), "{width}");
        assert_eq!(find(&s, "Reviewer    auth"), None, "{width}");
    }
}

fn cleared() -> (App, std::sync::mpsc::Receiver<Intent>) {
    let (mut app, intents) = connected();
    let tab = &mut app.tabs[0];
    tab.session = Some("s1".to_string());
    tab.name = "fix login".to_string();
    tab.agent_id = "local:reviewer".to_string();
    tab.lines = numbered(3);
    tab.turn = Some("t1".to_string());
    tab.following = true;
    tab.prompts = vec![crate::sample::approval("Engineer")];
    app.apply(running("s1", vec![subagent("a", RunState::Working, "c1")]));
    (app, intents)
}

#[test]
fn usage_opens_the_limits_menu_and_reads_it() {
    let (mut app, intents) = connected();
    intents.try_iter().for_each(drop);
    type_text(&mut app, "/usage");
    press(&mut app, "enter");
    assert_eq!(top_layer(&app), LayerKind::Menu(MenuId::Usage));
    assert_eq!(sent(&intents), [Intent::ReadMenu(MenuId::Usage)]);
}

#[test]
fn clear_starts_a_fresh_session_with_the_same_agent() {
    let (mut app, intents) = cleared();
    let tabs = app.tabs.len();
    type_text(&mut app, "/clear");
    press(&mut app, "enter");
    let tab = &app.tabs[0];
    assert_eq!(tab.session, None);
    assert_eq!(tab.name, "new session");
    assert!(tab.lines.is_empty() && tab.running.is_empty() && tab.prompts.is_empty());
    assert!(tab.turn.is_none() && !tab.following);
    assert_eq!(tab.agent_id, "local:reviewer");
    assert_eq!(app.tabs.len(), tabs);
    type_text(&mut app, "hi");
    press(&mut app, "enter");
    let sent = sent(&intents);
    assert!(
        matches!(&sent[..], [Intent::Send { session: None, agent, .. }] if agent == "local:reviewer"),
        "{sent:?}"
    );
}

#[test]
fn a_late_update_for_the_old_session_stays_out() {
    let (mut app, _intents) = cleared();
    type_text(&mut app, "/clear");
    press(&mut app, "enter");
    app.apply(item("s1", said("late", Tone::Reply, "r9")));
    app.apply(ended("t1"));
    assert!(app.tabs[0].lines.is_empty());
}

#[test]
fn a_context_reaches_its_sessions_tab_until_clear() {
    use crate::source::Context;
    let context = Context {
        used: 84_312,
        window: 200_000,
        threshold: 150_000,
    };
    let told = |session: &str| Update::Context {
        session: session.to_string(),
        context,
    };
    let (mut app, _intents) = cleared();
    app.apply(told("s2"));
    assert_eq!(app.tabs[0].context, None, "another session's");
    app.apply(told("s1"));
    assert_eq!(app.tabs[0].context, Some(context));
    type_text(&mut app, "/clear");
    press(&mut app, "enter");
    assert_eq!(app.tabs[0].context, None, "cleared");
    app.apply(told("s1"));
    assert_eq!(app.tabs[0].context, None, "the old session's stays out");
}

#[test]
fn clear_waits_for_a_starting_session() {
    let (mut app, _intents) = cleared();
    app.tabs[0].starting = true;
    type_text(&mut app, "/clear");
    press(&mut app, "enter");
    assert_eq!(app.notice.as_deref(), Some(STARTING));
    assert_eq!(app.tabs[0].lines.len(), 3);
}

#[test]
fn page_keys_scroll_the_conversation_past_the_rows() {
    for set in [Vim, Emacs] {
        let mut app = App::new(set, 132, 36);
        enter_on_session(&mut app, "pack registry");
        app.tabs[0].lines = numbered(100);
        app.tabs[0].prompts.clear();
        press(&mut app, "pgup");
        assert_eq!(app.tabs[0].scroll, 22, "{set:?}");
        assert_eq!(app.tabs[0].running_sel, None);
        press(&mut app, "pgup pgup pgup pgup pgup");
        assert_eq!(app.tabs[0].scroll, 77, "stops at the top");
        press(&mut app, "pgdn");
        assert_eq!(app.tabs[0].scroll, 55);
    }
}

#[test]
fn typing_while_a_row_is_selected_goes_to_the_box_in_emacs() {
    let mut app = App::new(Emacs, 132, 36);
    enter_on_session(&mut app, "pack registry");
    press(&mut app, "ctrl-up");
    assert_eq!(app.tabs[0].running_sel, Some(3));
    type_text(&mut app, "hi");
    assert_eq!(app.tabs[0].input.text(), "hi");
    assert_eq!(app.tabs[0].running_sel, None);
}

#[test]
fn i_on_a_row_starts_typing_in_vim() {
    let mut app = session_app();
    press(&mut app, "j i");
    assert_eq!(app.tabs[0].running_sel, None);
    assert_eq!(app.ctx(), KeyCtx::Input);
}

/// Opens the session on the row that says `text`. A sample session opens on its gate, which
/// the message box then leaves waiting.
fn enter_on_session(app: &mut App, text: &str) {
    app.focus = Pane::Sessions;
    app.sessions_sel = session_row(text);
    press(app, "enter");
    if app.focus == Pane::Panel {
        press(app, "shift-f6");
    }
}

#[test]
fn ctrl_w_moves_between_docked_panes() {
    let mut app = with_right_pane(App::new(Vim, 132, 36));
    press(&mut app, "esc");
    press(&mut app, "ctrl-w h");
    assert_eq!(app.focus, Pane::Sessions);
    press(&mut app, "ctrl-w h");
    assert_eq!(app.focus, Pane::Sessions);
    press(&mut app, "ctrl-w l");
    assert_eq!(app.focus, Pane::Agent);
    press(&mut app, "ctrl-w l");
    assert_eq!(app.focus, Pane::Sidebar);
    press(&mut app, "ctrl-w l");
    assert_eq!(app.focus, Pane::Sidebar);
    press(&mut app, "ctrl-w j ctrl-w k");
    assert_eq!(app.focus, Pane::Sidebar);
    press(&mut app, "ctrl-w h");
    assert_eq!(app.focus, Pane::Agent);
}

#[test]
fn a_pane_other_than_the_agents_leaves_input_mode() {
    for pane in [Pane::Sessions, Pane::Sidebar] {
        let mut app = App::new(Vim, 132, 36);
        app.focus_pane(pane);
        assert_eq!(app.mode, Mode::Normal, "{pane:?}");
    }
}

#[test]
fn ctrl_w_with_ctrl_still_held_moves_the_same_way() {
    let mut app = with_right_pane(App::new(Vim, 132, 36));
    press(&mut app, "esc ctrl-w ctrl-h");
    assert_eq!(app.focus, Pane::Sessions);
    press(&mut app, "ctrl-w ctrl-l ctrl-w ctrl-l");
    assert_eq!(app.focus, Pane::Sidebar);
}

#[test]
fn ctrl_w_while_writing_deletes_a_word_and_leaves_the_tab_alone() {
    let mut app = App::new(Vim, 132, 36);
    app.tabs.push(Tab::new_session());
    type_text(&mut app, "draft words");
    press(&mut app, "ctrl-w q");
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.tabs[0].input.text(), "draft q");
    assert_eq!(app.focus, Pane::Agent);
    assert_eq!(app.mode, Mode::Input);

    press(&mut app, "ctrl-w ctrl-w");
    type_text(&mut app, "/cl arg");
    press(&mut app, "ctrl-w");
    assert_eq!(app.tabs[0].input.text(), "/cl ");
    assert_eq!(app.slash, Some(0));
    press(&mut app, "ctrl-w");
    assert!(app.tabs[0].input.is_empty());
    assert_eq!(app.slash, None);
}

#[test]
fn ctrl_a_and_ctrl_e_reach_the_ends_of_the_line_in_emacs() {
    let mut app = App::new(Emacs, 132, 36);
    type_text(&mut app, "ac");
    press(&mut app, "ctrl-a");
    type_text(&mut app, "x");
    press(&mut app, "ctrl-e");
    type_text(&mut app, "y");
    assert_eq!(app.tabs[0].input.text(), "xacy");

    app.push_layer(LayerKind::Picker);
    type_text(&mut app, "ac");
    press(&mut app, "ctrl-a");
    type_text(&mut app, "x");
    press(&mut app, "ctrl-e");
    type_text(&mut app, "y");
    assert_eq!(app.layers[0].filter.text(), "xacy");
    assert_eq!(app.tabs[0].input.text(), "xacy");
}

#[test]
fn the_next_pane_key_cycles_the_same_stops_at_every_width() {
    let docked = |pane| (pane, vec![]);
    let popup = |kind| (Pane::Agent, vec![kind]);
    let (sidebar, sessions) = (LayerKind::Sidebar, LayerKind::Sessions);
    let sets = [
        (Regular, "", "f6"),
        (Vim, "esc", "ctrl-w w"),
        (Emacs, "", "ctrl-x o"),
    ];
    for (set, start, next) in sets {
        let cycles = [
            ((132, 36), [docked(Pane::Sidebar), docked(Pane::Sessions)]),
            ((110, 30), [popup(sidebar), docked(Pane::Sessions)]),
            ((45, 21), [popup(sidebar), popup(sessions)]),
        ];
        for ((width, height), [first, second]) in cycles {
            let walk = |mut app: App, stops: &[(Pane, Vec<LayerKind>)], case: &str| {
                press(&mut app, start);
                for stop in stops {
                    press(&mut app, next);
                    let at = (app.focus, kinds(&app));
                    assert_eq!(&at, stop, "{set:?} {width} {case}");
                }
            };
            let agent = docked(Pane::Agent);
            let sided = || with_right_pane(App::new(set, width, height));
            let stops = [first.clone(), second.clone(), agent.clone()];
            walk(sided(), &stops, "sidebar on");
            let stops = [second, agent.clone()];
            walk(App::new(set, width, height), &stops, "sidebar off");
            let mut app = sided();
            app.sessions_wanted = false;
            walk(app, &[first, agent], "no sessions");
        }
    }
}

#[test]
fn i_and_printable_keys_reach_the_message_box() {
    let mut app = App::new(Vim, 132, 36);
    press(&mut app, "esc");
    app.focus = Pane::Sidebar;
    press(&mut app, "i");
    assert_eq!(app.focus, Pane::Agent);
    assert_eq!(app.mode, Mode::Input);

    let mut app = App::new(Emacs, 132, 36);
    app.focus = Pane::Sessions;
    type_text(&mut app, "x");
    assert_eq!(app.focus, Pane::Agent);
    assert_eq!(app.tabs[0].input.text(), "x");
}

#[test]
fn rows_skip_non_selectable_and_clamp() {
    let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
    press(&mut app, "esc ctrl-w h");
    assert_eq!(app.sessions_sel, session_row("cli ux redesign"));
    for text in ["flaky", "pack registry", "eval baseline"] {
        press(&mut app, "j");
        assert_eq!(app.sessions_sel, session_row(text));
    }
    for _ in 0..20 {
        press(&mut app, "j");
    }
    assert_eq!(app.sessions_sel, app.session_rows().len() - 1);
    for _ in 0..20 {
        press(&mut app, "k");
    }
    assert_eq!(app.sessions_sel, session_row("cli ux redesign"));

    press(&mut app, "ctrl-w l ctrl-w l");
    let files = app.view_sel[View::Diff as usize];
    press(&mut app, "j");
    assert_eq!(app.view_sel[View::Diff as usize], files + 1);
    press(&mut app, "k");
    assert_eq!(app.view_sel[View::Diff as usize], files);
}

#[test]
fn opening_a_session_reuses_an_empty_tab_and_never_duplicates() {
    let mut app = App::new(Vim, 132, 36);
    enter_on_session(&mut app, "flaky");
    assert_eq!(app.tabs.len(), 1);
    assert_eq!(app.tabs[0].name, "flaky");
    assert_eq!(app.tabs[0].agent, "Reviewer");
    assert_eq!(app.focus, Pane::Agent);
    assert_eq!(app.mode, Mode::Normal);
    assert!(find(&screen(&app), "Group the sign-in").is_some());
    assert!(find(&screen(&app), "Allow Reviewer").is_some());

    enter_on_session(&mut app, "cli ux");
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.active, 1);
    enter_on_session(&mut app, "flaky");
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.active, 0);
}

#[test]
fn a_tab_with_messages_is_not_reused() {
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "hi");
    press(&mut app, "enter");
    enter_on_session(&mut app, "flaky");
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.tabs[0].name, "new session");
}

#[test]
fn tab_keys_step_through_sessions_in_sidebar_order() {
    for (set, next, prev) in [
        (Regular, "ctrl-pgdn", "ctrl-pgup"),
        (Vim, "g t", "g T"),
        (Emacs, "ctrl-x n", "ctrl-x p"),
    ] {
        let mut app = App::new(set, 132, 36);
        let rows: Vec<usize> = app
            .session_rows()
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row.action, RowAction::OpenSession(_)))
            .map(|(at, _)| at)
            .collect();
        let id = |row: usize| match app.session_rows()[row].action {
            RowAction::OpenSession(index) => Some(app.sessions[index].id.clone()),
            _ => None,
        };
        let (first, second, last) = (id(rows[0]), id(rows[1]), id(*rows.last().unwrap()));
        app.open_session(rows[0]);
        assert_eq!(app.tabs[app.active].session, first, "{set:?}");
        press(&mut app, next);
        assert_eq!(app.tabs[app.active].session, second, "{set:?}");
        press(&mut app, prev);
        assert_eq!(app.tabs[app.active].session, first, "{set:?}");
        press(&mut app, prev);
        assert_eq!(app.tabs[app.active].session, last, "{set:?}");
        press(&mut app, next);
        assert_eq!(app.tabs[app.active].session, first, "{set:?}");
    }
}

#[test]
fn stepping_sessions_from_a_sidebar_moves_focus_to_the_agent_pane() {
    let mut app = App::new(Vim, 132, 36);
    press(&mut app, "esc ctrl-w h g t");
    assert_eq!(app.focus, Pane::Panel, "the session opens on its gate");
}

#[test]
fn closing() {
    let mut app = App::new(Vim, 132, 36);
    press(&mut app, "esc ctrl-w h ctrl-w q");
    assert!(!app.wanted().sessions);
    assert_eq!(app.focus, Pane::Agent);
    assert_eq!(app.tabs.len(), 1);

    let mut app = App::new(Emacs, 132, 36);
    app.focus = Pane::Sidebar;
    press(&mut app, "ctrl-x 0");
    assert!(!app.wanted().sidebar);
    assert_eq!(app.focus, Pane::Agent);
}

#[test]
fn docked_toggles_flip_wanted() {
    let mut app = with_right_pane(App::new(Vim, 132, 36));
    let edge = find(&screen(&app), "enter send").map(|(_, column)| column);
    press(&mut app, "esc ctrl-w ]");
    assert!(!app.wanted().sidebar);
    let s = screen(&app);
    assert_eq!(find(&s, "Diff"), None);
    assert!(find(&s, "enter send").map(|(_, column)| column) > edge);

    press(&mut app, "ctrl-w ]");
    assert!(app.wanted().sidebar);
    assert!(find(&screen(&app), "Diff").is_some());

    let mut app = with_right_pane(App::new(Emacs, 132, 36));
    press(&mut app, "ctrl-x [");
    assert!(!app.wanted().sessions);
    assert_eq!(find(&screen(&app), "TODAY"), None);
    press(&mut app, "ctrl-x [");
    assert!(app.wanted().sessions);
    assert!(find(&screen(&app), "TODAY").is_some());
}

#[test]
fn toggling_a_focused_sidebar_off_moves_focus_to_the_agent_pane() {
    let mut app = App::new(Vim, 132, 36);
    press(&mut app, "esc ctrl-w l ctrl-w ]");
    assert_eq!(app.focus, Pane::Agent);
}

#[test]
fn rail_shows_only_while_wanted() {
    let mut app = with_right_pane(App::new(Vim, 132, 36));
    press(&mut app, "esc ctrl-w ]");
    app.handle(Event::Resize(104, 30));
    assert_eq!(find(&screen(&app), "+0"), None);

    app.handle(Event::Resize(132, 36));
    press(&mut app, "ctrl-w ]");
    app.handle(Event::Resize(104, 30));
    assert!(find(&screen(&app), "+0").is_some());
}

#[test]
fn focus_falls_to_agent_when_its_pane_disappears() {
    let mut app = App::new(Vim, 132, 36);
    app.focus = Pane::Sidebar;
    app.handle(Event::Resize(104, 30));
    assert_eq!(app.focus, Pane::Agent);

    let mut app = App::new(Vim, 132, 36);
    app.focus = Pane::Sessions;
    app.handle(Event::Resize(70, 24));
    assert_eq!(app.focus, Pane::Agent);
}

#[test]
fn focus_survives_the_too_small_screen() {
    let mut app = with_right_pane(App::new(Vim, 132, 36));
    press(&mut app, "esc ctrl-w l ctrl-w l");
    assert_eq!(app.focus, Pane::Sidebar);
    app.handle(Event::Resize(40, 10));
    assert_eq!(app.focus, Pane::Sidebar);
    app.handle(Event::Resize(132, 36));
    assert_eq!(app.focus, Pane::Sidebar);
    app.handle(Event::Resize(40, 10));
    app.handle(Event::Resize(104, 30));
    assert_eq!(app.focus, Pane::Agent);
}

#[test]
fn file_opens_its_diff_and_back_returns() {
    let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
    press(&mut app, "esc ctrl-w l ctrl-w l enter");
    assert_eq!(app.diff, Some(2), "the newest file lists first");
    let s = screen(&app);
    assert!(find(&s, "+pub fn run() {").is_some());
    assert!(find(&s, "esc back to files").is_some());
    assert_eq!(find(&s, "next hunk"), None);
    assert_eq!(find(&s, "3 files   +"), None);

    press(&mut app, "esc");
    assert_eq!(app.diff, None);
    assert!(find(&screen(&app), "3 files   +").is_some());

    let mut app = with_right_pane(with_sample_session(App::new(Emacs, 132, 36)));
    press(&mut app, "ctrl-x o enter");
    let s = screen(&app);
    assert!(find(&s, "ctrl-g back to files").is_some());
    assert_eq!(find(&s, "esc back"), None);
    press(&mut app, "ctrl-g");
    assert!(find(&screen(&app), "3 files   +").is_some());
}

#[test]
fn changing_the_view_leaves_the_diff() {
    let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
    press(&mut app, "esc ctrl-w l ctrl-w l enter");
    assert_eq!(app.diff, Some(2));
    app.set_view(View::Workflows);
    assert_eq!(app.diff, None);
    assert!(find(&screen(&app), "2 running").is_some());
}

#[test]
fn a_tall_diff_scrolls_to_its_last_row_at_the_smallest_height() {
    let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 16)));
    press(&mut app, "esc ctrl-w l ctrl-w l j j enter");
    let s = screen(&app);
    assert!(find(&s, "M cli/args.rs  +3 -3").is_some());
    assert_eq!(find(&s, "esc back to files"), None);

    press(&mut app, "j j j");
    let s = screen(&app);
    assert!(find(&s, "esc back to files").is_some());
    assert_eq!(find(&s, "M cli/args.rs  +3 -3"), None);

    press(&mut app, "j j j k k k");
    assert!(find(&screen(&app), "M cli/args.rs  +3 -3").is_some());
}

#[test]
fn a_fresh_diff_starts_at_its_top() {
    let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 16)));
    press(&mut app, "esc ctrl-w l ctrl-w l j j enter j esc enter");
    assert!(find(&screen(&app), "M cli/args.rs  +3 -3").is_some());
}

#[test]
fn slash_opens_only_as_the_first_character() {
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "/");
    assert_eq!(app.slash, Some(0));
    let s = screen(&app);
    assert_eq!(find(&s, " Commands "), Some((16, 29)));
    assert_eq!(
        find(&s, " /new       pick an agent for a new session"),
        Some((18, 30))
    );
    assert!(find(&s, "/quit").is_some());
    assert_eq!(find(&s, "▎"), Some((30, 28)));
    let buf = buffer(&app);
    assert_eq!(buf[(29, 18)].symbol(), "›");
    assert_eq!(buf[(31, 18)].fg, theme::BRAND);
    assert_ne!(buf[(31, 19)].fg, theme::BRAND);
    assert_ne!(buf[(31, 19)].fg, theme::FAINT);

    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "a/");
    assert_eq!(app.slash, None);
    press(&mut app, "enter");
    assert_eq!(app.tabs[0].lines[0].text, "a/");
}

#[test]
fn filters_completes_and_runs() {
    let mut app = App::new(Vim, 132, 36);
    app.tabs[0].lines = numbered(3);
    type_text(&mut app, "/cl");
    let s = screen(&app);
    assert!(find(&s, "/clear").is_some());
    assert_eq!(find(&s, "/new"), None);
    press(&mut app, "tab");
    assert_eq!(app.tabs[0].input.text(), "/clear");
    assert_eq!(app.slash, Some(0));
    press(&mut app, "enter");
    assert!(app.tabs[0].lines.is_empty());
    assert!(app.tabs[0].input.is_empty());
    assert_eq!(app.slash, None);
}

#[test]
fn next_and_prev_choose_what_runs() {
    let mut app = with_right_pane(App::new(Vim, 132, 36));
    type_text(&mut app, "/");
    press(&mut app, "ctrl-n down");
    assert_eq!(app.slash, Some(2));
    press(&mut app, "ctrl-p");
    assert_eq!(app.slash, Some(1));
    press(&mut app, "tab");
    assert_eq!(app.tabs[0].input.text(), "/goal");

    let mut app = with_right_pane(App::new(Vim, 132, 36));
    type_text(&mut app, "/");
    for _ in 0..20 {
        press(&mut app, "ctrl-n");
    }
    assert_eq!(app.slash, Some(12));
    type_text(&mut app, "c");
    assert_eq!(app.slash, Some(0));
    press(&mut app, "enter");
    assert!(!app.should_quit());
}

#[test]
fn the_list_closes_without_losing_the_text() {
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "/c");
    press(&mut app, "esc");
    assert_eq!(app.slash, None);
    assert_eq!(app.tabs[0].input.text(), "/c");
    assert_eq!(app.mode, Mode::Input);
    assert_eq!(find(&screen(&app), " Commands "), None);
    press(&mut app, "esc");
    assert_eq!(app.mode, Mode::Normal);

    let mut app = App::new(Emacs, 132, 36);
    type_text(&mut app, "/c");
    press(&mut app, "ctrl-g");
    assert_eq!(app.slash, None);
    assert_eq!(app.tabs[0].input.text(), "/c");
    type_text(&mut app, "x");
    assert_eq!(app.slash, None);
    press(&mut app, "enter");
    assert_eq!(app.tabs[0].lines[0].text, "/cx");
    assert!(app.tabs[0].input.is_empty());

    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "/");
    press(&mut app, "bs");
    assert_eq!(app.slash, None);
    assert!(app.tabs[0].input.is_empty());
    assert_eq!(find(&screen(&app), " Commands "), None);
    type_text(&mut app, "/c");
    press(&mut app, "esc bs");
    assert_eq!(app.tabs[0].input.text(), "/");
    assert_eq!(app.slash, None);

    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "/c");
    press(&mut app, "home");
    assert_eq!(app.slash, Some(0));
    type_text(&mut app, "a");
    assert_eq!(app.tabs[0].input.text(), "a/c");
    assert_eq!(app.slash, None);
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "/c");
    press(&mut app, "home");
    app.handle(Event::Paste("a".to_string()));
    assert_eq!(app.tabs[0].input.text(), "a/c");
    assert_eq!(app.slash, None);
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "/c");
    press(&mut app, "ctrl-c");
    assert!(app.tabs[0].input.is_empty());
    assert_eq!(app.slash, None);

    let mut app = App::new(Emacs, 132, 36);
    app.tabs.push(Tab::new_session());
    type_text(&mut app, "/");
    press(&mut app, "ctrl-x n");
    assert_eq!(app.slash, None);

    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "/zzz");
    assert!(find(&screen(&app), "no matches").is_some());
    press(&mut app, "enter");
    assert_eq!(app.notice.as_deref(), Some("unknown command: /zzz"));
    assert_eq!(app.tabs[0].input.text(), "/zzz");
    assert!(app.tabs[0].lines.is_empty());
}

#[test]
fn each_command_does_what_the_table_says() {
    let run = |width, height, text: &str| {
        let mut app = App::new(Vim, width, height);
        app.tabs[app.active].sidebar = false;
        app.tabs[0].lines = numbered(3);
        app.mode = Mode::Input;
        type_text(&mut app, text);
        press(&mut app, "enter");
        assert!(app.tabs[0].input.is_empty(), "{text}");
        app
    };
    let top = |app: &App| app.layers.last().map(|layer| layer.kind);

    assert_eq!(top(&run(132, 36, "/new")), Some(LayerKind::Picker));
    assert!(run(132, 36, "/clear").tabs[0].lines.is_empty());

    let jobs = run(132, 36, "/jobs");
    assert_eq!(jobs.view, View::Agents);
    assert!(jobs.wanted().sidebar);
    assert!(jobs.layers.is_empty());
    let jobs = run(70, 24, "/jobs");
    assert_eq!(jobs.view, View::Agents);
    assert_eq!(top(&jobs), Some(LayerKind::Sidebar));

    assert_eq!(top(&run(132, 36, "/help")), Some(LayerKind::Keys));
    assert!(run(132, 36, "/quit").should_quit());

    let mut goal = App::new(Vim, 132, 36);
    type_text(&mut goal, "/goal");
    press(&mut goal, "enter");
    assert_eq!(goal.tabs[0].input.text(), "/goal ");
}

#[test]
fn emacs_slash_from_sessions() {
    let mut app = App::new(Emacs, 132, 36);
    app.focus = Pane::Sessions;
    type_text(&mut app, "/");
    assert_eq!(app.focus, Pane::Agent);
    assert_eq!(app.slash, Some(0));
}

#[test]
fn every_command_reachable_at_60_by_16() {
    let mut app = App::new(Vim, 60, 16);
    type_text(&mut app, "/");
    let s = screen(&app);
    assert_eq!(find(&s, " Commands "), Some((4, 3)));
    assert_eq!(find(&s, "/quit"), None);
    for _ in 0..7 {
        press(&mut app, "ctrl-n");
    }
    let s = screen(&app);
    let (row, column) = find(&s, "/quit").expect("the last command");
    assert_eq!(buffer(&app)[(column, row)].fg, theme::BRAND);
    assert_eq!(
        find(&s, "tab complete · enter run · esc close").map(|(r, _)| r),
        Some(9)
    );
    assert_eq!(buffer(&app)[(1, 3)].bg, theme::BG);
}

#[test]
fn switch_key_set_is_not_a_slash_command() {
    let mut app = with_right_pane(App::new(Vim, 132, 36));
    type_text(&mut app, "/");
    assert_eq!(app.slash_matches().len(), 13);
    type_text(&mut app, "switch");
    assert!(app.slash_matches().is_empty());
    assert!(find(&screen(&app), "no matches").is_some());
}

#[test]
fn the_list_has_its_own_hints_and_footer_in_each_set() {
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "/");
    let s = screen(&app);
    let hint = "INSERT   tab complete   enter run   esc close";
    assert_eq!(find(&s, hint), Some((34, 28)));
    assert!(find(&s, "tab complete · enter run · esc close").is_some());

    let mut app = App::new(Emacs, 132, 36);
    type_text(&mut app, "/");
    let s = screen(&app);
    let hint = "tab complete   enter run   ctrl-g close";
    assert_eq!(find(&s, hint), Some((34, 28)));
    let footer = "tab complete · enter run · ctrl-g close";
    assert_eq!(find(&s, footer).map(|(row, _)| row), Some(27));
}

#[test]
fn tab_with_no_list_does_nothing() {
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "hi");
    press(&mut app, "tab");
    assert_eq!(app.tabs[0].input.text(), "hi");
    assert_eq!(app.slash, None);
}

#[test]
fn a_session_never_takes_over_a_tab_with_a_picked_agent() {
    let mut app = App::new(Vim, 132, 36);
    app.open_tab_with_agent(1);
    enter_on_session(&mut app, "cli ux");
    assert_eq!(app.tabs.len(), 3);
    assert_eq!(app.active, 2);
    assert_eq!(app.tabs[1].name, "new session");
    assert_eq!(app.tabs[1].agent, "Reviewer");
    assert_eq!(app.tabs[2].agent, "Engineer");
}

#[test]
fn a_session_never_takes_over_a_tab_with_a_draft() {
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "hi");
    enter_on_session(&mut app, "flaky");
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.active, 1);
    assert_eq!(app.tabs[0].name, "new session");
    assert_eq!(app.tabs[0].agent, "Engineer");
    assert_eq!(app.tabs[0].input.text(), "hi");
    assert!(app.tabs[1].input.is_empty());
}

#[test]
fn esc_and_a_named_key_in_one_read_act_as_two_keys() {
    let alt_enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    let mut app = App::new(Vim, 132, 36);
    press(&mut app, "esc ctrl-w h");
    app.sessions_sel = session_row("flaky");
    app.handle(alt_enter.clone());
    assert_eq!(app.tabs[0].name, "flaky");

    // While typing, `esc enter` in one read is taken as alt-enter, a line break.
    let mut app = App::new(Vim, 132, 36);
    type_text(&mut app, "hi");
    app.handle(alt_enter);
    assert_eq!(app.mode, Mode::Input);
    assert_eq!(app.tabs[0].input.text(), "hi\n");
    assert!(app.tabs[0].lines.is_empty());
}

#[test]
fn only_inserting_text_moves_focus_to_the_box() {
    let mut app = App::new(Emacs, 132, 36);
    type_text(&mut app, "hi");
    app.focus = Pane::Sidebar;
    for key in ["bs", "del", "left", "right", "home", "end"] {
        press(&mut app, key);
        assert_eq!(app.focus, Pane::Sidebar, "{key}");
        assert_eq!(app.tabs[0].input.text(), "hi", "{key}");
    }
    type_text(&mut app, "x");
    assert_eq!(app.focus, Pane::Agent);
    assert_eq!(app.tabs[0].input.text(), "hix");
}

/// Wherever the keys are: normal mode, a menu, the search line, a picker over the bar.
#[test]
fn a_second_ctrl_c_quits_from_any_layer() {
    let setups: [&dyn Fn(&mut App); 4] = [
        &|app| press(app, "esc"),
        &|app| app.push_layer(LayerKind::Menu(crate::sample::MenuId::Accounts)),
        &|app| press(app, "esc /"),
        &|app| {
            type_text(app, "/new");
            press(app, "enter");
        },
    ];
    for (at, setup) in setups.iter().enumerate() {
        let mut app = App::new(Vim, 132, 36);
        setup(&mut app);
        press(&mut app, "ctrl-c");
        assert_eq!(app.notice.as_deref(), Some("ctrl-c again to quit"), "{at}");
        assert!(!app.should_quit(), "{at}");
        press(&mut app, "ctrl-c");
        assert!(app.should_quit(), "{at}");
    }
}

#[test]
fn sending_on_a_session_tab_leaves_a_blank_after_the_transcript() {
    let mut app = App::new(Vim, 132, 36);
    enter_on_session(&mut app, "flaky");
    press(&mut app, "i");
    type_text(&mut app, "hi");
    press(&mut app, "enter");
    let lines = &app.tabs[0].lines;
    let sent = lines.len() - 4;
    assert_eq!(lines[sent].text, "hi");
    assert_eq!(lines[sent - 1].text, "");
    assert_eq!(lines[sent - 2].text, "run  cargo test -p gents-cli");
}

#[test]
fn only_the_back_row_of_a_diff_changes_with_the_key_set() {
    let emacs = with_sample_session(App::new(Emacs, 132, 36));
    let vim = with_sample_session(App::new(Vim, 132, 36));
    for file in 0..3 {
        let rows = emacs.diff_rows(file);
        let (last, rest) = rows.split_last().expect("rows");
        assert_eq!(last.0, " ctrl-g back to files");
        let vim_rows = vim.diff_rows(file);
        let (vim_last, vim_rest) = vim_rows.split_last().expect("rows");
        assert_eq!(vim_last.0, " esc back to files");
        assert_eq!(rest, vim_rest);
        assert!(rest.len() > 3, "{rest:?}");
    }
}

fn listed(name: &str, day: Day, state: SessionState) -> Session {
    Session {
        id: name.to_string(),
        agent: "Engineer".to_string(),
        name: name.to_string(),
        tab: name.to_string(),
        day,
        state,
    }
}

fn texts(rows: &[SidebarRow]) -> Vec<&str> {
    rows.iter().map(|row| row.text.as_ref()).collect()
}

#[test]
fn session_rows_group_by_day_with_marks() {
    let sessions = [
        listed("one", Day::Today, SessionState::Active),
        listed("two", Day::Today, SessionState::Error),
        listed("three", Day::Yesterday, SessionState::Idle),
        listed("four", Day::Older, SessionState::Idle),
    ];
    let rows = session_rows(&sessions, Some("one"), &["three"]);
    assert_eq!(
        texts(&rows),
        [
            " TODAY",
            " • one",
            " ◦ two",
            "",
            " YESTERDAY",
            " ! three",
            "",
            " OLDER",
            " ◦ four"
        ]
    );
    let tones: Vec<Tone> = rows.iter().map(|row| row.tone).collect();
    use Tone::{Label, Plain, Secondary};
    assert_eq!(
        tones,
        [Label, Plain, Plain, Plain, Label, Plain, Plain, Label, Secondary]
    );
    assert_eq!(rows[2].action, RowAction::OpenSession(1));
    assert_eq!(
        (rows[5].name.as_ref(), rows[5].date),
        ("three", "yesterday")
    );
}

#[test]
fn an_older_session_gets_its_own_group() {
    let rows = session_rows(
        &[
            listed("new", Day::Today, SessionState::Idle),
            listed("old", Day::Older, SessionState::Idle),
        ],
        None,
        &[],
    );
    assert_eq!(texts(&rows), [" TODAY", " ◦ new", "", " OLDER", " ◦ old"]);
    assert_eq!(rows[4].action, RowAction::OpenSession(1));
    assert_eq!(rows[4].date, "older");
}

fn connected() -> (App, std::sync::mpsc::Receiver<Intent>) {
    let (mut app, receiver) = crate::testing::connected(Vim, 132, 36);
    app.agents = crate::sample::agents();
    (app, receiver)
}

fn said(text: &str, tone: Tone, item: &str) -> ChatLine {
    ChatLine {
        text: text.to_string(),
        tone,
        item: Some(item.to_string()),
        change: None,
        under: None,
        tool: None,
        request: None,
    }
}

fn item(session: &str, line: ChatLine) -> Update {
    Update::Item {
        session: session.to_string(),
        line,
    }
}

/// The tab's own line for the message the app sent as `request`.
fn own(text: &str, request: &str) -> ChatLine {
    said(text, Tone::You, &own_item(request))
}

/// The session's row of the message sent as `request`.
fn row_of(text: &str, item: &str, request: &str) -> ChatLine {
    ChatLine {
        request: Some(request.to_string()),
        ..said(text, Tone::You, item)
    }
}

#[test]
fn a_reply_naming_a_request_does_not_take_your_own_line_s_place() {
    let (mut app, intents) = connected();
    type_text(&mut app, "hello");
    press(&mut app, "enter");
    let request = request_of(&sent(&intents));
    let tab = app.tabs[0].id;
    app.apply(Update::Started {
        tab,
        session: "s1".to_string(),
    });
    let reply = ChatLine {
        request: Some(request.clone()),
        ..said("hi", Tone::Reply, "m1")
    };
    app.apply(item("s1", reply.clone()));
    assert_eq!(
        app.tabs[0].lines,
        [reply, blank(), own("hello", &request), blank()],
        "a reply's request names its turn, not the own line it replaces"
    );
}

#[test]
fn reopening_keeps_your_line_when_only_a_reply_names_the_request() {
    let (mut app, intents) = connected();
    app.tabs[0].session = Some("s1".to_string());
    type_text(&mut app, "next");
    press(&mut app, "enter");
    let request = request_of(&sent(&intents));
    let reply = ChatLine {
        request: Some(request.clone()),
        ..said("hi", Tone::Reply, "m1")
    };
    app.apply(Update::Opened {
        session: "s1".to_string(),
        lines: vec![reply.clone(), blank()],
    });
    assert_eq!(
        app.tabs[0].lines,
        [reply, blank(), own("next", &request), blank()],
        "only a user row for the request publishes the own line"
    );
}

#[test]
fn a_new_tab_draws_your_line_before_any_update_and_sends_it() {
    let (mut app, intents) = connected();
    type_text(&mut app, "hello");
    press(&mut app, "enter");
    let sends = sent(&intents);
    assert!(
        matches!(&sends[..], [Intent::Send { session: None, text, .. }] if text == "hello"),
        "{sends:?}"
    );
    let request = request_of(&sends);
    assert_eq!(app.tabs[0].session, None, "before Started");
    assert_eq!(app.tabs[0].lines, [own("hello", &request), blank()]);
    assert!(app.tabs[0].input.is_empty());
}

#[test]
fn the_reply_keeps_your_line_and_its_row_takes_its_place() {
    let (mut app, intents) = connected();
    type_text(&mut app, "hello");
    press(&mut app, "enter");
    let request = request_of(&sent(&intents));
    let tab = app.tabs[0].id;
    app.apply(Update::Started {
        tab,
        session: "s1".to_string(),
    });
    app.apply(turn(&request));
    assert_eq!(app.tabs[0].lines, [own("hello", &request), blank()]);
    app.apply(item("s1", row_of("hello", "m0", &request)));
    assert_eq!(app.tabs[0].session.as_deref(), Some("s1"));
    assert_eq!(
        app.tabs[0].lines,
        [row_of("hello", "m0", &request), blank()]
    );
}

#[test]
fn two_sends_of_equal_text_keep_two_lines_each_replaced_by_its_own_row() {
    let (mut app, intents) = connected();
    app.tabs[0].session = Some("s1".to_string());
    for _ in 0..2 {
        type_text(&mut app, "hi");
        press(&mut app, "enter");
    }
    let sends = sent(&intents);
    let [first, second] = &sends[..] else {
        panic!("two sends: {sends:?}");
    };
    let (first, second) = (
        request_of(std::slice::from_ref(first)),
        request_of(std::slice::from_ref(second)),
    );
    assert_ne!(first, second);
    app.apply(item("s1", row_of("hi", "m1", &second)));
    assert_eq!(
        app.tabs[0].lines,
        [
            own("hi", &first),
            blank(),
            row_of("hi", "m1", &second),
            blank()
        ]
    );
    app.apply(item("s1", row_of("hi", "m2", &first)));
    assert_eq!(
        app.tabs[0].lines,
        [
            row_of("hi", "m2", &first),
            blank(),
            row_of("hi", "m1", &second),
            blank()
        ]
    );
}

#[test]
fn a_row_told_under_the_live_text_shows_its_message_once() {
    let (mut app, _intents, request) = sent_hi();
    app.apply(item("s1", said("thinking", Tone::Reply, "m1")));
    assert_eq!(
        app.tabs[0].lines,
        [
            said("thinking", Tone::Reply, "m1"),
            blank(),
            own("hi", &request),
            blank()
        ]
    );
    app.apply(item("s1", row_of("hi", "m1", &request)));
    assert_eq!(app.tabs[0].lines, [row_of("hi", "m1", &request), blank()]);
}

/// The tab keeps its own line for `request` undrawn and shows the message as not sent in the
/// strip.
fn assert_unsent(app: &App, text: &str, request: &str) {
    assert_eq!(app.tabs[0].lines, [own(text, request), blank()]);
    let unsent = [(request.to_string(), text.to_string())];
    assert_eq!(app.tabs[0].unsent, unsent);
}

/// A tab on session `s1` that sent "hi", and the identity it sent it under.
fn sent_hi() -> (App, std::sync::mpsc::Receiver<Intent>, String) {
    let (mut app, intents) = connected();
    app.tabs[0].session = Some("s1".to_string());
    type_text(&mut app, "hi");
    press(&mut app, "enter");
    let request = request_of(&sent(&intents));
    (app, intents, request)
}

/// `sent_hi`, refused.
fn refused_hi() -> (App, std::sync::mpsc::Receiver<Intent>, String) {
    let (mut app, intents, request) = sent_hi();
    app.apply(Update::StartFailed {
        tab: app.tabs[0].id,
        message: "refused".to_string(),
        request: Some(request.clone()),
    });
    (app, intents, request)
}

#[test]
fn a_refused_send_leaves_your_line_marked_not_sent() {
    let (app, _intents, request) = refused_hi();
    assert_unsent(&app, "hi", &request);
}

/// A failure and its reason are in del: the row that says your message was not sent, not your
/// message above it.
#[test]
fn the_not_sent_row_is_in_del_and_your_text_is_not() {
    let (mut app, _intents, request) = sent_hi();
    app.apply(ended_unclaimed(&request, Ending::Interrupted));
    let status = "not sent   interrupted";
    let buf = buffer(&app);
    let (y, x) = find(&screen(&app), status).expect("the not-sent row");
    let ink = |x: u16, y: u16| buf[(x, y)].fg;
    let written = status.char_indices().filter(|(_, ch)| *ch != ' ');
    for (at, _) in written {
        assert_eq!(ink(x + at as u16, y), theme::DEL, "{status} at {at}");
    }
    assert_eq!([ink(x, y - 1), ink(x + 1, y - 1)], [theme::DEFAULT; 2]);
}

#[test]
fn a_send_with_no_reply_by_the_deadline_is_marked_not_sent() {
    let (mut app, _intents, request) = sent_hi();
    let now = Instant::now();
    assert!(app.waiting(), "the deadline needs a clock");
    app.tick(now);
    assert_eq!(app.tabs[0].lines, [own("hi", &request), blank()]);
    app.tick(now + SEND_DEADLINE);
    assert_unsent(&app, "hi", &request);
    assert!(!app.waiting());
}

#[test]
fn a_message_the_source_cannot_take_is_marked_not_sent() {
    let (mut app, _intents) = connected();
    app.tabs[0].session = Some("s1".to_string());
    let (gone, receiver) = std::sync::mpsc::channel();
    drop(receiver);
    app.intents = Some(gone);
    type_text(&mut app, "hi");
    press(&mut app, "enter");
    let request = app.sent[0].request.clone();
    assert_unsent(&app, "hi", &request);
    assert!(app.tabs[0].input.is_empty(), "the line holds the message");
}

#[test]
fn retry_sends_the_same_message_under_the_same_identity() {
    let (mut app, intents, request) = refused_hi();
    type_text(&mut app, "/retry");
    press(&mut app, "enter");
    let again = Intent::Send {
        tab: app.tabs[0].id,
        session: Some("s1".to_string()),
        agent: app.tabs[0].agent_id.clone(),
        text: "hi".to_string(),
        request: request.clone(),
        images: Vec::new(),
        steer: false,
    };
    assert_eq!(sent(&intents), [again]);
    assert_eq!(app.tabs[0].lines, [own("hi", &request), blank()]);
}

#[test]
fn retry_on_a_tab_still_starting_waits_again_and_sends_nothing() {
    let (mut app, intents) = connected();
    type_text(&mut app, "hi");
    press(&mut app, "enter");
    let request = request_of(&sent(&intents));
    app.tick(Instant::now() + SEND_DEADLINE);
    assert_unsent(&app, "hi", &request);
    type_text(&mut app, "/retry");
    press(&mut app, "enter");
    assert!(
        sent(&intents).is_empty(),
        "the first send is still the source's"
    );
    assert_eq!(app.notice.as_deref(), Some(STARTING));
    assert_eq!(app.tabs[0].lines, [own("hi", &request), blank()]);
    assert!(app.waiting());
}

#[test]
fn a_reply_after_the_deadline_shows_its_turn_working() {
    let (mut app, _intents, request) = sent_hi();
    app.tick(Instant::now() + SEND_DEADLINE);
    assert!(!app.tabs[0].following);
    app.apply(turn(&request));
    assert!(app.tabs[0].following, "its turn runs");
}

#[test]
fn a_reply_after_its_row_landed_shows_its_turn_working() {
    let (mut app, _intents, request) = sent_hi();
    app.tick(Instant::now() + SEND_DEADLINE);
    app.apply(Update::Item {
        session: "s1".to_string(),
        line: row_of("hi", "m1", &request),
    });
    assert!(app.sent.is_empty(), "the row took the line's place");
    app.apply(turn(&request));
    assert!(app.tabs[0].following, "its turn runs");
}

#[test]
fn a_pending_send_keeps_the_tab_working_when_the_earlier_turn_ends() {
    let (mut app, _intents, request) = sent_hi();
    app.apply(turn(&request));
    type_text(&mut app, "more");
    press(&mut app, "enter");
    app.apply(Update::TurnEnded {
        session: "s1".to_string(),
        turn: request,
    });
    assert_eq!(app.tabs[0].turn, None);
    assert!(app.tabs[0].following, "the later send is pending");
}

#[test]
fn a_refused_second_send_keeps_the_running_turn_working() {
    let (mut app, intents, request) = sent_hi();
    app.apply(turn(&request));
    type_text(&mut app, "more");
    press(&mut app, "enter");
    let more = request_of(&sent(&intents));
    app.apply(Update::StartFailed {
        tab: app.tabs[0].id,
        message: "refused".to_string(),
        request: Some(more),
    });
    assert!(app.tabs[0].following, "the first turn still runs");
}

#[test]
fn a_refused_send_stops_working_under_another_clients_turn() {
    let (mut app, intents) = connected();
    app.tabs[0].session = Some("s1".to_string());
    app.apply(turn("desktop"));
    type_text(&mut app, "hi");
    press(&mut app, "enter");
    app.apply(Update::StartFailed {
        tab: app.tabs[0].id,
        message: "refused".to_string(),
        request: Some(request_of(&sent(&intents))),
    });
    assert!(
        !app.tabs[0].following,
        "the desktop's turn is not the tab's"
    );
}

/// `sent_hi` answered by its turn, then "more" sent while that turn runs and accepted behind it.
fn more_behind_hi() -> (App, std::sync::mpsc::Receiver<Intent>, String, String) {
    let (mut app, intents, hi) = sent_hi();
    app.apply(turn(&hi));
    type_text(&mut app, "more");
    press(&mut app, "enter");
    let more = request_of(&sent(&intents));
    app.apply(Update::Accepted {
        session: "s1".to_string(),
        request: more.clone(),
    });
    (app, intents, hi, more)
}

/// What Stop sends for the turn `turn` of the tab's session.
fn stop_of(app: &App, turn: &str) -> Intent {
    Intent::Interrupt {
        session: "s1".to_string(),
        agent: app.tabs[0].agent_id.clone(),
        turn: turn.to_string(),
    }
}

#[test]
fn a_message_accepted_behind_the_running_turn_leaves_stop_and_working_on_it() {
    let (mut app, intents, hi, _more) = more_behind_hi();
    assert_eq!(app.tabs[0].turn.as_deref(), Some(hi.as_str()));
    assert_eq!(app.tabs[0].own_turn.as_deref(), Some(hi.as_str()));
    assert!(app.tabs[0].following, "the running turn is the tab's");
    assert!(!app.waiting(), "the accepted message waits on no reply");
    press(&mut app, "ctrl-c");
    assert_eq!(intents.try_recv(), Ok(stop_of(&app, &hi)));
}

#[test]
fn an_accepted_messages_turn_shows_working_when_it_starts() {
    let (mut app, intents, hi, more) = more_behind_hi();
    app.apply(Update::TurnEnded {
        session: "s1".to_string(),
        turn: hi,
    });
    app.apply(turn(&more));
    assert!(app.tabs[0].following, "the accepted message is the tab's");
    assert_eq!(app.tabs[0].own_turn.as_deref(), Some(more.as_str()));
    press(&mut app, "ctrl-c");
    assert_eq!(intents.try_recv(), Ok(stop_of(&app, &more)));
}

#[test]
fn a_message_accepted_while_the_tab_follows_no_turn_stops_it_working() {
    let (mut app, _intents, hi) = sent_hi();
    app.apply(Update::Accepted {
        session: "s1".to_string(),
        request: hi,
    });
    assert!(!app.tabs[0].following, "the tab follows no turn");
}

#[test]
fn an_unsent_line_read_again_with_its_row_is_sent() {
    let (mut app, intents, request) = sent_hi();
    app.tick(Instant::now() + SEND_DEADLINE);
    app.apply(Update::Opened {
        session: "s1".to_string(),
        lines: vec![row_of("hi", "m1", &request)],
    });
    assert_eq!(app.tabs[0].lines, [row_of("hi", "m1", &request)]);
    type_text(&mut app, "/retry");
    press(&mut app, "enter");
    assert!(sent(&intents).is_empty(), "the session holds it");
}

/// The runtime ended `request` in session `s1` before claiming it.
fn ended_unclaimed(request: &str, ending: Ending) -> Update {
    Update::Ended {
        session: "s1".to_string(),
        request: request.to_string(),
        ending,
    }
}

/// What was the tab's own line for `request`, marked as its request ended.
fn ended_line(text: &str, request: &str, mark: &str) -> ChatLine {
    ChatLine {
        text: format!("{text}\n{mark}"),
        item: None,
        ..own(text, request)
    }
}

#[test]
fn a_sent_line_whose_request_ended_unclaimed_shows_it_was_not_sent() {
    let (mut app, _intents, request) = sent_hi();
    app.apply(turn(&request));
    app.apply(ended_unclaimed(&request, Ending::Interrupted));
    let line = ended_line("hi", &request, "not sent   interrupted");
    assert_eq!(app.tabs[0].lines, [line.clone(), blank()]);
    app.apply(ended_unclaimed(&request, Ending::Interrupted));
    assert_eq!(
        app.tabs[0].lines,
        [line, blank()],
        "told twice, marked once"
    );
}

#[test]
fn an_unsent_line_whose_request_ended_offers_no_retry() {
    let (mut app, intents, request) = sent_hi();
    app.tick(Instant::now() + SEND_DEADLINE);
    app.apply(ended_unclaimed(&request, Ending::Expired));
    let line = ended_line("hi", &request, "not sent   expired");
    assert_eq!(app.tabs[0].lines, [line, blank()]);
    type_text(&mut app, "/retry");
    press(&mut app, "enter");
    assert!(
        sent(&intents).is_empty(),
        "a resend returns the ended request"
    );
}

#[test]
fn an_ended_line_keeps_its_place_and_a_reopen_drops_it() {
    let (mut app, _intents, request) = sent_hi();
    app.apply(ended_unclaimed(&request, Ending::Failed));
    let later = said("later", Tone::You, "m2");
    app.apply(Update::Item {
        session: "s1".to_string(),
        line: later.clone(),
    });
    let ended = ended_line("hi", &request, "not sent   failed");
    assert_eq!(app.tabs[0].lines, [ended, blank(), later.clone(), blank()]);
    app.apply(Update::Opened {
        session: "s1".to_string(),
        lines: vec![later.clone()],
    });
    assert_eq!(app.tabs[0].lines, [later]);
}

#[test]
fn a_line_whose_request_was_replaced_is_drawn_no_more() {
    let (mut app, _intents, request) = sent_hi();
    app.apply(ended_unclaimed(&request, Ending::Replaced));
    assert!(app.tabs[0].lines.is_empty());
    assert!(!app.waiting());
}

#[test]
fn discard_releases_an_unsent_line_and_sends_nothing() {
    let (mut app, intents, _request) = refused_hi();
    type_text(&mut app, "/discard");
    press(&mut app, "enter");
    assert!(app.tabs[0].lines.is_empty());
    assert!(sent(&intents).is_empty());
    type_text(&mut app, "/retry");
    press(&mut app, "enter");
    assert!(sent(&intents).is_empty(), "nothing left to retry");
}

#[test]
fn an_unsent_line_whose_row_lands_is_sent() {
    let (mut app, intents, request) = refused_hi();
    app.apply(item("s1", row_of("hi", "m0", &request)));
    assert_eq!(app.tabs[0].lines, [row_of("hi", "m0", &request), blank()]);
    type_text(&mut app, "/retry");
    press(&mut app, "enter");
    assert!(sent(&intents).is_empty(), "the session holds it");
}

#[test]
fn reopening_keeps_your_lines_the_session_has_not_published() {
    let (mut app, intents) = connected();
    app.tabs[0].session = Some("s1".to_string());
    type_text(&mut app, "next");
    press(&mut app, "enter");
    let request = request_of(&sent(&intents));
    let earlier = said("earlier", Tone::Reply, "m0");
    app.apply(Update::Opened {
        session: "s1".to_string(),
        lines: vec![earlier.clone(), blank()],
    });
    assert_eq!(
        app.tabs[0].lines,
        [earlier, blank(), own("next", &request), blank()]
    );
}

#[test]
fn an_item_seen_again_replaces_its_line() {
    let (mut app, _intents) = connected();
    app.tabs[0].session = Some("s1".to_string());
    app.apply(item("s1", said("working", Tone::Reply, "r1")));
    app.apply(item("s1", said("  … run   ls", Tone::Warn, "c1")));
    app.apply(item("s1", said("worked", Tone::Reply, "r1")));
    assert_eq!(
        app.tabs[0].lines,
        [
            said("worked", Tone::Reply, "r1"),
            blank(),
            said("  … run   ls", Tone::Warn, "c1"),
            blank()
        ]
    );
}

#[test]
fn opening_a_connected_session_emits_open_and_shows_opened() {
    let (mut app, intents) = connected();
    app.sessions = crate::sample::sessions();
    enter_on_session(&mut app, "flaky");
    let open = Intent::Open {
        session: "flaky recovery test".to_string(),
        agent: "Reviewer".to_string(),
    };
    assert_eq!(intents.try_recv(), Ok(open));
    assert!(app.tabs[0].lines.is_empty());

    app.apply(Update::Opened {
        session: "flaky recovery test".to_string(),
        lines: sample_chat(),
    });
    assert_eq!(app.tabs[0].lines, sample_chat());
    assert_eq!(app.mode, Mode::Normal);
    assert!(find(&screen(&app), "Group the sign-in").is_some());
}

#[test]
fn updates_for_a_session_no_tab_shows_are_dropped() {
    let (mut app, _intents) = connected();
    let before = app.tabs.clone();
    for update in [
        Update::Started {
            tab: 99,
            session: "s1".to_string(),
        },
        item("s1", said("hi", Tone::You, "u1")),
        Update::Opened {
            session: "s1".to_string(),
            lines: sample_chat(),
        },
        running("s1", crate::sample::running()),
        Update::Delta {
            session: "s1".to_string(),
            item: "r1".to_string(),
            text: "hi".to_string(),
            tone: Tone::Reply,
        },
        turn("t1"),
        ended("t1"),
    ] {
        app.apply(update);
    }
    assert_eq!(app.tabs, before);
}

#[test]
fn a_closed_source_marks_the_connection_lost() {
    let (mut app, intents) = connected();
    drop(intents);
    type_text(&mut app, "hello");
    press(&mut app, "enter");
    assert!(
        matches!(app.connection, Connection::Lost(_)),
        "{:?}",
        app.connection
    );
}

#[test]
fn a_skill_a_closed_source_returns_leaves_the_tab_idle() {
    let (mut app, intents) = connected();
    type_slash(&mut app, "/commit fix the bug");
    drop(intents);
    press(&mut app, "enter");
    assert!(!app.tabs[0].following, "nothing was sent");
}

fn node(name: &str, local: bool) -> NodeRef {
    NodeRef {
        did: format!("did:key:{name}"),
        name: name.to_string(),
        local,
    }
}

#[test]
fn the_node_told_first_is_kept() {
    let (mut app, _intents) = connected();
    app.apply(Update::Node(node("studio", true)));
    assert_eq!(app.node, Some(node("studio", true)));
}

#[test]
fn an_unsent_goal_returns_to_its_tab_without_overwriting_new_text() {
    let (mut app, _intents) = connected();
    let tab = &mut app.tabs[0];
    let id = tab.id;
    tab.input.set("next draft");
    let goal = Intent::SetGoal {
        tab: id,
        session: None,
        agent: tab.agent_id.clone(),
        objective: "finish".into(),
    };
    app.apply(goal.unsent_submission().unwrap());
    assert_eq!(app.tabs[0].input.text(), "next draft\n/goal finish");
}

#[test]
fn a_switch_keeps_each_nodes_tabs_and_drafts() {
    let (studio, rack) = (node("studio", true), node("rack-7", false));
    let (mut app, intents) = connected();
    app.apply(Update::Node(studio.clone()));
    app.tabs[0].session = Some("s1".to_string());
    type_text(&mut app, "for studio");
    app.tabs[0].turn = Some("old-turn".into());
    app.tabs[0].following = true;
    app.use_node(rack.clone(), true);
    app.submit();
    assert_eq!(app.tabs[0].input.text(), "for studio");

    app.apply(Update::Node(rack.clone()));
    assert_eq!(app.tabs.len(), 1);
    assert!(app.tabs[0].input.is_empty());
    assert_eq!(app.node, Some(rack.clone()));
    assert_eq!(app.last_node, Some(studio.clone()));
    assert!(app.layers.is_empty());
    assert_eq!(app.connection, Connection::Connecting);
    sent(&intents);

    app.apply(Update::Node(studio));
    assert!(app.tabs[0].turn.is_none());
    assert!(!app.tabs[0].following);
    assert_eq!(app.tabs[0].input.text(), "for studio");
    let open = Intent::Open {
        session: "s1".to_string(),
        agent: app.tabs[0].agent_id.clone(),
    };
    assert!(sent(&intents).contains(&open));
    assert_eq!(app.last_node, Some(rack));

    app.apply(Update::Agents(crate::sample::agents()));
    app.open_tab_with_agent(0);
    let mut ids: Vec<_> = app.tabs.iter().map(|tab| tab.id).collect();
    ids.dedup();
    assert_eq!(ids.len(), app.tabs.len(), "{ids:?}");
}

#[test]
fn switching_node_keeps_theme_and_motion() {
    let (mut app, _intents) = connected();
    app.apply(Update::Node(node("studio", true)));
    app.theme = theme::Theme::Light;
    app.motion = false;
    app.apply(Update::Node(node("rack-7", false)));
    assert_eq!((app.theme, app.motion), (theme::Theme::Light, false));
}

#[test]
fn an_unsent_line_retries_under_its_identity_after_a_switch_away_and_back() {
    let (studio, rack) = (node("studio", true), node("rack-7", false));
    let (mut app, intents, request) = refused_hi();
    app.apply(Update::Node(studio.clone()));
    app.apply(Update::Node(rack));
    app.apply(Update::Node(studio));
    app.apply(Update::Agents(crate::sample::agents()));
    sent(&intents);
    assert_unsent(&app, "hi", &request);
    press(&mut app, "i");
    type_text(&mut app, "/retry");
    press(&mut app, "enter");
    let again = Intent::Send {
        tab: app.tabs[0].id,
        session: Some("s1".to_string()),
        agent: app.tabs[0].agent_id.clone(),
        text: "hi".to_string(),
        request,
        images: Vec::new(),
        steer: false,
    };
    assert_eq!(sent(&intents), [again]);
}

#[test]
fn a_switch_back_asks_the_new_source_to_read_the_tabs_sent_requests() {
    let (studio, rack) = (node("studio", true), node("rack-7", false));
    let (mut app, intents, request) = sent_hi();
    app.apply(turn(&request));
    app.apply(Update::Node(studio.clone()));
    app.apply(Update::Node(rack));
    app.apply(Update::Node(studio));
    let watch = Intent::Watch {
        session: "s1".to_string(),
        requests: vec![request],
    };
    assert!(sent(&intents).contains(&watch));
}

#[test]
fn a_remote_session_is_never_shown_as_one_to_continue_here() {
    let (mut app, _intents) = connected();
    app.apply(Update::Node(node("studio", true)));
    app.tabs[0].session = Some("s1".to_string());

    app.apply(Update::Node(node("rack-7", false)));
    app.tabs[0].session = Some("r1".to_string());
    assert_eq!(app.shown_session(), None);

    app.apply(Update::Node(node("studio", true)));
    assert_eq!(app.shown_session(), Some("s1"));
}

fn delta(item: &str, text: &str, tone: Tone) -> Update {
    Update::Delta {
        session: "s1".to_string(),
        item: item.to_string(),
        text: text.to_string(),
        tone,
    }
}

fn turn(turn: &str) -> Update {
    Update::Turn {
        session: "s1".to_string(),
        turn: turn.to_string(),
    }
}

fn ended(turn: &str) -> Update {
    Update::TurnEnded {
        session: "s1".to_string(),
        turn: turn.to_string(),
    }
}

#[test]
fn deltas_append_to_the_reply_in_order() {
    let (mut app, _intents) = connected();
    app.tabs[0].session = Some("s1".to_string());
    app.apply(item("s1", said("", Tone::Reply, "r1")));
    for text in ["Moving ", "them", " under auth"] {
        app.apply(delta("r1", text, Tone::Reply));
    }
    let reply = said("Moving them under auth", Tone::Reply, "r1");
    assert_eq!(app.tabs[0].lines, [reply, blank()]);
}

#[test]
fn a_delta_for_a_new_item_starts_a_line_in_its_tone() {
    let (mut app, _intents) = connected();
    app.tabs[0].session = Some("s1".to_string());
    app.apply(item("s1", said("  … run   ls", Tone::Warn, "c1")));
    app.apply(delta("c1/output", "Cargo.toml", Tone::Label));
    app.apply(delta("c1/output", "\nsrc", Tone::Label));
    assert_eq!(
        app.tabs[0].lines,
        [
            said("  … run   ls", Tone::Warn, "c1"),
            blank(),
            said("Cargo.toml\nsrc", Tone::Label, "c1/output"),
            blank()
        ]
    );
}

/// `gents --continue SESSION`: the starter tab binds it before any list is read, so text
/// typed while the lists load goes to it, and the list names the tab once it comes.
#[test]
fn a_continued_session_binds_the_starter_tab_before_the_lists() {
    let (mut app, intents) = connected();
    let session = crate::sample::sessions()[0].clone();
    app.apply(Update::Continue {
        session: session.id.clone(),
        agent: Some(session.agent.clone()),
    });
    assert_eq!(app.tabs.len(), 1);
    assert_eq!(app.tabs[0].session.as_deref(), Some(session.id.as_str()));
    assert_eq!(app.tabs[0].agent_id, session.agent);
    let open = Intent::Open {
        session: session.id.clone(),
        agent: session.agent.clone(),
    };
    assert_eq!(intents.try_recv(), Ok(open));

    app.apply(Update::Sessions(crate::sample::sessions()));
    assert_eq!(app.tabs.len(), 1);
    assert_eq!(app.tabs[0].name, session.tab);

    app.apply(Update::Continue {
        session: "other".to_string(),
        agent: None,
    });
    assert_eq!(app.tabs[0].session.as_deref(), Some(session.id.as_str()));
    assert!(intents.try_recv().is_err(), "a bound tab is never rebound");
}

#[test]
fn ctrl_c_stops_a_running_turn_only_with_an_empty_box() {
    let (mut app, intents) = connected();
    app.tabs[0].session = Some("s1".to_string());
    app.apply(turn("t1"));
    type_text(&mut app, "draft");
    press(&mut app, "ctrl-c");
    assert!(app.tabs[0].input.is_empty());
    assert!(
        intents.try_recv().is_err(),
        "clearing the box stops nothing"
    );

    press(&mut app, "ctrl-c");
    let stop = Intent::Interrupt {
        session: "s1".to_string(),
        agent: "Engineer".to_string(),
        turn: "t1".to_string(),
    };
    assert_eq!(intents.try_recv(), Ok(stop));
    assert_eq!(app.notice.as_deref(), Some("stopping the turn"));

    app.apply(ended("t1"));
    press(&mut app, "ctrl-c");
    assert!(intents.try_recv().is_err());
    assert_eq!(app.notice.as_deref(), Some("ctrl-c again to quit"));
    assert!(
        !app.should_quit(),
        "the press that stopped the turn was not the first"
    );
}

#[test]
fn s_in_normal_mode_stops_the_running_turn_and_keeps_the_draft() {
    let (mut app, intents) = connected();
    app.tabs[0].session = Some("s1".to_string());
    press(&mut app, "esc");
    press(&mut app, "s");
    assert!(intents.try_recv().is_err());
    assert_eq!(app.notice.as_deref(), Some("nothing is running"));

    app.apply(turn("t1"));
    press(&mut app, "i");
    type_text(&mut app, "draft");
    press(&mut app, "esc");
    press(&mut app, "s");
    let stop = Intent::Interrupt {
        session: "s1".to_string(),
        agent: "Engineer".to_string(),
        turn: "t1".to_string(),
    };
    assert_eq!(intents.try_recv(), Ok(stop));
    assert_eq!(app.notice.as_deref(), Some("stopping the turn"));
    assert_eq!(app.tabs[0].input.text(), "draft");
}

#[test]
fn wrapped_rows_follow_a_changed_line_and_width() {
    let mut tab = Tab::new_session();
    tab.lines = vec![ChatLine {
        text: "one two three".to_string(),
        tone: Tone::Plain,
        item: None,
        change: None,
        under: None,
        tool: None,
        request: None,
    }];
    let rows = |tab: &Tab, width| -> Vec<String> {
        tab.wrapped_rows(width)
            .into_iter()
            .map(|(row, _)| row)
            .collect()
    };
    assert_eq!(rows(&tab, 20), ["one two three"]);
    assert_eq!(rows(&tab, 8), ["one two", "three"]);
    tab.lines[0].text.push_str(" four");
    assert_eq!(rows(&tab, 8), ["one two", "three", "four"]);
    tab.lines[0].tone = Tone::Reply;
    assert_eq!(tab.wrapped_rows(8)[0].1, Tone::Reply);
    tab.lines.clear();
    assert!(rows(&tab, 8).is_empty());
}

#[test]
fn an_older_turn_ending_leaves_the_newer_one() {
    let (mut app, intents) = connected();
    app.tabs[0].session = Some("s1".to_string());
    app.apply(turn("A"));
    app.apply(turn("B"));
    app.apply(ended("A"));
    assert_eq!(app.tabs[0].turn.as_deref(), Some("B"));
    press(&mut app, "ctrl-c");
    let stop = Intent::Interrupt {
        session: "s1".to_string(),
        agent: "Engineer".to_string(),
        turn: "B".to_string(),
    };
    assert_eq!(intents.try_recv(), Ok(stop));
    app.apply(ended("B"));
    assert_eq!(app.tabs[0].turn, None);
}

#[test]
fn a_relist_keeps_the_selected_session() {
    let (mut app, _intents) = connected();
    let today = |name| listed(name, Day::Today, SessionState::Idle);
    app.apply(Update::Sessions(vec![today("one"), today("two")]));
    app.sessions_sel = 1;
    assert_eq!(app.session_rows()[app.sessions_sel].text, " ◦ one");

    app.apply(Update::Sessions(vec![today("two"), today("one")]));
    assert_eq!(app.session_rows()[app.sessions_sel].text, " ◦ one");
}

#[test]
fn a_refreshed_list_keeps_the_selection_in_range() {
    let (mut app, _intents) = connected();
    app.apply(Update::Sessions(crate::sample::sessions()));
    enter_on_session(&mut app, "weekly triage");
    app.sessions_sel = app.session_rows().len() - 1;

    let mut renamed = listed("weekly triage", Day::Today, SessionState::Idle);
    renamed.tab = "triage, renamed".to_string();
    app.apply(Update::Sessions(vec![renamed]));
    assert_eq!(app.sessions_sel, 1);
    assert_eq!(
        app.session_rows()[app.sessions_sel].text,
        " • weekly triage"
    );
    assert_eq!(app.tabs[0].name, "triage, renamed");

    app.apply(Update::SessionState {
        session: "weekly triage".to_string(),
        state: SessionState::Error,
    });
    let row = &app.session_rows()[1];
    assert_eq!(
        (row.text.as_ref(), row.tone),
        (" • weekly triage", Tone::Plain)
    );
}

fn with_runtime_agents() -> (App, std::sync::mpsc::Receiver<Intent>) {
    let (mut app, receiver) = crate::testing::connected(Vim, 132, 36);
    let agent = |id: &str, name: &str| Agent {
        id: id.to_string(),
        name: name.to_string(),
        text: format!(" {name}"),
        tone: Tone::Plain,
        model: None,
        account: None,
        role: None,
        ready: crate::source::Readiness::Ready,
    };
    app.apply(Update::Agents(vec![
        agent("local:default", "default"),
        agent("local:reviewer", "reviewer"),
    ]));
    (app, receiver)
}

fn agent_of(tab: &Tab) -> (&str, &str) {
    (&tab.agent, &tab.agent_id)
}

#[test]
fn a_starter_tab_already_sent_from_keeps_its_agent_and_sends_no_prompt() {
    let (mut app, intents) = with_runtime_agents();
    type_text(&mut app, "mine");
    press(&mut app, "enter");
    intents.try_recv().expect("the user's own send");

    app.apply(Update::Begin {
        agent: Some("local:reviewer".to_string()),
        prompt: Some("hello".to_string()),
    });

    assert_eq!(agent_of(&app.tabs[0]), ("default", "local:default"));
    assert!(intents.try_recv().is_err());
}

#[test]
fn a_new_session_tab_takes_the_default_agent() {
    let (mut app, _intents) = with_runtime_agents();
    app.push_layer(LayerKind::Picker);
    press(&mut app, "enter");
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(agent_of(&app.tabs[1]), ("default", "local:default"));

    type_text(&mut app, "/new");
    press(&mut app, "enter enter");
    assert_eq!(app.tabs.len(), 3);
    assert_eq!(agent_of(&app.tabs[2]), ("default", "local:default"));
}

fn opened(session: &str) -> Update {
    Update::Opened {
        session: session.to_string(),
        lines: sample_chat(),
    }
}

#[test]
fn opened_leaves_a_draft_typed_while_it_loaded() {
    let (mut app, _intents) = connected();
    app.sessions = crate::sample::sessions();
    enter_on_session(&mut app, "flaky");
    type_text(&mut app, "dr");
    app.apply(opened("flaky recovery test"));
    assert_eq!(app.tabs[0].lines, sample_chat());
    assert_eq!(app.mode, Mode::Input);
    assert_eq!(app.focus, Pane::Agent);
    type_text(&mut app, "aft :");
    assert_eq!(app.tabs[0].input.text(), "draft :");
    assert!(app.layers.is_empty());
}

#[test]
fn opened_for_a_tab_in_the_background_moves_nothing() {
    let (mut app, _intents) = connected();
    app.sessions = crate::sample::sessions();
    enter_on_session(&mut app, "flaky");
    enter_on_session(&mut app, "cli ux");
    assert_eq!((app.active, app.mode), (1, Mode::Input));
    app.apply(opened("flaky recovery test"));
    assert_eq!(app.tabs[0].lines, sample_chat());
    assert_eq!((app.active, app.mode), (1, Mode::Input));
}

#[test]
fn a_tab_starts_one_session_however_fast_it_sends() {
    let (mut app, intents) = connected();
    type_text(&mut app, "one");
    press(&mut app, "enter");
    type_text(&mut app, "two");
    press(&mut app, "enter");
    let first = intents.try_recv().expect("the first send");
    assert!(
        matches!(&first, Intent::Send { session: None, text, .. } if text == "one"),
        "{first:?}"
    );
    assert!(intents.try_recv().is_err(), "the second send waits");
    let waiting = "starting the session, try again in a moment";
    assert_eq!(app.notice.as_deref(), Some(waiting));
    assert_eq!(app.tabs[0].input.text(), "two");

    let tab = app.tabs[0].id;
    app.apply(Update::Started {
        tab,
        session: "s1".to_string(),
    });
    press(&mut app, "enter");
    let second = intents.try_recv().expect("the send after Started");
    assert!(
        matches!(&second, Intent::Send { session: Some(session), text, .. }
            if session == "s1" && text == "two"),
        "{second:?}"
    );
}

#[test]
fn a_failed_start_frees_the_tab_to_send_again() {
    let (mut app, intents) = connected();
    type_text(&mut app, "one");
    press(&mut app, "enter");
    assert!(intents.try_recv().is_ok());
    assert!(app.tabs[0].starting);

    app.apply(Update::StartFailed {
        tab: 99,
        message: "elsewhere".to_string(),
        request: None,
    });
    assert!(app.tabs[0].starting, "another tab's failure");
    assert_eq!(app.notice, None);

    let tab = app.tabs[0].id;
    app.apply(Update::StartFailed {
        tab,
        message: "the runtime refused the thread".to_string(),
        request: None,
    });
    assert!(!app.tabs[0].starting);
    let refused = "the runtime refused the thread";
    assert_eq!(app.notice.as_deref(), Some(refused));
    assert!(app.tabs[0].input.is_empty());

    type_text(&mut app, "two");
    press(&mut app, "enter");
    let again = intents.try_recv().expect("a send after the failure");
    assert!(
        matches!(&again, Intent::Send { session: None, text, .. } if text == "two"),
        "{again:?}"
    );
}

#[test]
fn a_session_opened_while_the_first_tab_starts_gets_its_own_tab() {
    let (mut app, intents) = connected();
    app.sessions = crate::sample::sessions();
    type_text(&mut app, "hello");
    press(&mut app, "enter");
    assert!(intents.try_recv().is_ok());
    let first = app.tabs[0].id;
    enter_on_session(&mut app, "flaky");
    let flaky = Some("flaky recovery test");
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.tabs[0].session, None);
    assert_eq!(app.tabs[1].session.as_deref(), flaky);

    app.apply(Update::Started {
        tab: first,
        session: "s-new".to_string(),
    });
    assert_eq!(app.tabs[0].session.as_deref(), Some("s-new"));
    assert_eq!(app.tabs[1].session.as_deref(), flaky);
    app.apply(Update::Started {
        tab: first,
        session: "s-again".to_string(),
    });
    assert_eq!(app.tabs[0].session.as_deref(), Some("s-new"), "bound once");
}

#[test]
fn a_lost_source_keeps_the_draft_and_says_why() {
    let why = "runtime closed: check `gents status`, then reopen the shell";
    let lost = || Update::Connection(Connection::Lost(why.to_string()));
    let (mut app, intents) = connected();
    app.apply(lost());
    type_text(&mut app, "hello");
    press(&mut app, "enter");
    assert!(intents.try_recv().is_err());
    assert_eq!(app.tabs[0].input.text(), "hello");
    assert!(!app.tabs[0].starting);
    assert_eq!(app.notice.as_deref(), Some(why));

    app.sessions = crate::sample::sessions();
    press(&mut app, "ctrl-c");
    enter_on_session(&mut app, "flaky");
    assert!(intents.try_recv().is_err());
    assert_eq!(app.tabs[0].session, None);
    assert_eq!(app.notice.as_deref(), Some(why));

    app.tabs[0].session = Some("s1".to_string());
    app.apply(turn("t1"));
    app.focus = Pane::Agent;
    press(&mut app, "ctrl-c");
    assert!(intents.try_recv().is_err());
    assert_eq!(app.notice.as_deref(), Some(why));

    let (mut app, _receiver) = crate::testing::connected(Vim, 132, 36);
    app.apply(lost());
    type_text(&mut app, "hello");
    press(&mut app, "enter");
    assert_eq!(app.notice.as_deref(), Some(why), "before the agents arrive");
    assert_eq!(app.tabs[0].input.text(), "hello");
}

#[test]
fn the_sample_prompt_takes_its_keys() {
    for (key, notice, gone) in [
        ("1", Some("acknowledged"), true),
        ("enter", Some("acknowledged"), true),
        ("esc", None, false),
    ] {
        let mut app = with_right_pane(App::new(Vim, 132, 36));
        enter_on_session(&mut app, "flaky");
        press(&mut app, "f6");
        assert_eq!(app.focus, Pane::Panel);
        assert!(find(&screen(&app), "Allow Reviewer").is_some());
        press(&mut app, key);
        assert_eq!(app.notice.as_deref(), notice, "{key}");
        let shown = find(&screen(&app), "Allow Reviewer").is_some();
        assert_eq!(shown, !gone, "{key}");
    }
    let mut app = with_right_pane(App::new(Vim, 132, 36));
    enter_on_session(&mut app, "flaky");
    press(&mut app, "f6 a y n");
    assert_eq!(app.notice, None);
    assert!(find(&screen(&app), "Allow Reviewer").is_some(), "no always");

    let mut app = with_right_pane(App::new(Vim, 132, 36));
    press(&mut app, "esc");
    for key in ["1", "y", "n", "a"] {
        press(&mut app, key);
        assert_eq!(app.notice, None, "{key}");
    }

    let mut app = with_right_pane(App::new(Emacs, 132, 36));
    enter_on_session(&mut app, "flaky");
    press(&mut app, "y");
    assert_eq!(app.notice, None);
    assert_eq!(app.tabs[0].input.text(), "y");

    let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
    app.view = View::Agents;
    press(&mut app, "esc ctrl-w l ctrl-w l enter");
    assert_eq!(app.notice, None, "a background call is not selectable");
}

fn commit_skill(agent: &str) -> Update {
    Update::Skills {
        agent: agent.to_string(),
        skills: vec![Skill {
            id: "commit".to_string(),
            name: "commit".to_string(),
            about: "Commit staged changes".to_string(),
        }],
    }
}

/// Types `text`, with the tab agent's skills told once the list opens.
fn type_slash(app: &mut App, text: &str) {
    type_text(app, "/");
    app.apply(commit_skill(&app.tabs[app.active].agent_id.clone()));
    type_text(app, &text[1..]);
}

#[test]
fn opening_the_list_reads_the_agents_skills() {
    let (mut app, intents) = connected();
    type_text(&mut app, "/go");
    let read = Intent::ReadSkills {
        agent: app.tabs[0].agent_id.clone(),
    };
    assert_eq!(intents.try_iter().collect::<Vec<_>>(), [read]);
}

#[test]
fn skills_list_after_the_commands() {
    let (mut app, _intents) = connected();
    type_slash(&mut app, "/");
    for _ in 0..15 {
        press(&mut app, "ctrl-n");
    }
    let s = screen(&app);
    let (quit, _) = find(&s, " /quit").expect("the last command shown");
    let (skill, _) = find(&s, " /commit    Commit staged changes").expect("the skill");
    assert!(skill > quit, "{skill} > {quit}");
    assert!(find(&s, " Commands and skills ").is_some());
}

#[test]
fn skills_for_another_agent_are_not_listed() {
    let (mut app, _intents) = connected();
    type_text(&mut app, "/");
    app.apply(commit_skill("other"));
    let rows = app.slash_matches();
    assert_eq!(rows.len(), 13);
    assert!(rows.iter().all(|row| row.name != "commit"));
}

#[test]
fn a_skill_runs_with_the_text_after_it() {
    let (mut app, intents) = connected();
    let (tab, agent) = (app.tabs[0].id, app.tabs[0].agent_id.clone());
    type_slash(&mut app, "/commit fix the bug");
    press(&mut app, "enter");
    let skill = |session: Option<&str>, text: &str| Intent::SendSkill {
        tab,
        session: session.map(str::to_string),
        agent: agent.clone(),
        skill: "commit".to_string(),
        text: text.to_string(),
        images: Vec::new(),
    };
    assert_eq!(sent(&intents), [skill(None, "fix the bug")]);
    assert!(app.tabs[0].input.is_empty());
    assert_eq!(app.slash, None);
    assert!(app.tabs[0].following);

    app.apply(Update::Started {
        tab,
        session: "s1".to_string(),
    });
    type_slash(&mut app, "/commit");
    press(&mut app, "enter");
    assert_eq!(sent(&intents), [skill(Some("s1"), "")]);
}

/// Opens the list, with the tab agent offered `skills` as `(id, name)`.
fn offer(app: &mut App, skills: &[(&str, &str)]) {
    type_text(app, "/");
    let skills = skills.iter().map(|(id, name)| Skill {
        id: id.to_string(),
        name: name.to_string(),
        about: "Builds tables".to_string(),
    });
    app.apply(Update::Skills {
        agent: app.tabs[app.active].agent_id.clone(),
        skills: skills.collect(),
    });
}

/// The skill rows listed, as the name shown and the id run.
fn skill_rows(app: &App) -> Vec<(String, String)> {
    let rows = app.slash_matches().into_iter();
    rows.filter_map(|row| match row.run {
        SlashRun::Skill(id) => Some((row.name, id)),
        SlashRun::Effect(_) => None,
    })
    .collect()
}

fn row(shown: &str, id: &str) -> (String, String) {
    (shown.to_string(), id.to_string())
}

fn skill_sent(app: &App, skill: &str, text: &str) -> Intent {
    Intent::SendSkill {
        tab: app.tabs[0].id,
        session: None,
        agent: app.tabs[0].agent_id.clone(),
        skill: skill.to_string(),
        text: text.to_string(),
        images: Vec::new(),
    }
}

#[test]
fn a_skill_shows_and_takes_its_name_without_its_namespace() {
    let skills = [("gents::data", "data"), ("gents::pages", "pages")];
    let (mut app, intents) = connected();
    offer(&mut app, &skills);
    let rows = [row("data", "gents::data"), row("pages", "gents::pages")];
    assert_eq!(skill_rows(&app), rows);

    type_text(&mut app, "data fix it");
    assert_eq!(skill_rows(&app), [row("data", "gents::data")]);
    let s = screen(&app);
    assert!(find(&s, " /data      Builds tables").is_some());
    assert!(find(&s, "gents::").is_none());
    press(&mut app, "enter");
    assert_eq!(sent(&intents), [skill_sent(&app, "gents::data", "fix it")]);

    let (mut app, intents) = connected();
    offer(&mut app, &skills);
    type_text(&mut app, "gents::data fix it");
    press(&mut app, "enter");
    assert_eq!(sent(&intents), [skill_sent(&app, "gents::data", "fix it")]);
}

#[test]
fn an_exact_name_or_full_id_lists_first() {
    let skills = [
        ("gents::dashboard-data", "dashboard-data"),
        ("gents::data-tables", "data-tables"),
        ("gents::data", "data"),
    ];
    for (typed, matches) in [("Data", 3), ("gents::data", 2)] {
        let (mut app, intents) = connected();
        offer(&mut app, &skills);
        type_text(&mut app, &format!("{typed} fix it"));
        let rows = skill_rows(&app);
        assert_eq!(rows.len(), matches, "{typed}: {rows:?}");
        assert_eq!(rows[0], row("data", "gents::data"), "{typed}");
        press(&mut app, "enter");
        assert_eq!(sent(&intents), [skill_sent(&app, "gents::data", "fix it")]);
    }
}

#[test]
fn skills_sharing_a_name_show_their_namespace_and_the_name_runs_neither() {
    let skills = [
        ("acme::Data", "Data"),
        ("gents::data", "data"),
        ("gents::pages", "pages"),
    ];
    let (mut app, intents) = connected();
    offer(&mut app, &skills);
    let rows = [
        row("acme::Data", "acme::Data"),
        row("gents::data", "gents::data"),
        row("pages", "gents::pages"),
    ];
    assert_eq!(skill_rows(&app), rows);

    type_text(&mut app, "data fix it");
    assert_eq!(skill_rows(&app), []);
    press(&mut app, "enter");
    assert!(sent(&intents).is_empty());
    assert_eq!(app.notice.as_deref(), Some("unknown command: /data fix it"));

    let (mut app, intents) = connected();
    offer(&mut app, &skills);
    type_text(&mut app, "gents::data fix it");
    press(&mut app, "enter");
    assert_eq!(sent(&intents), [skill_sent(&app, "gents::data", "fix it")]);
}

#[test]
fn a_skill_named_like_a_command_does_not_shadow_it() {
    let skills = [("gents::goal", "goal"), ("acme::Help", "Help")];
    let (mut app, intents) = connected();
    offer(&mut app, &skills);
    let rows = [
        row("gents::goal", "gents::goal"),
        row("acme::Help", "acme::Help"),
    ];
    assert_eq!(skill_rows(&app), rows);

    type_text(&mut app, "goal ship it");
    press(&mut app, "enter");
    let goal = Intent::SetGoal {
        tab: app.tabs[0].id,
        session: None,
        agent: app.tabs[0].agent_id.clone(),
        objective: "ship it".to_string(),
    };
    assert_eq!(sent(&intents), [goal]);

    let (mut app, intents) = connected();
    offer(&mut app, &skills);
    type_text(&mut app, "gents::goal ship it");
    press(&mut app, "enter");
    assert_eq!(sent(&intents), [skill_sent(&app, "gents::goal", "ship it")]);
}

#[test]
fn the_list_filters_on_the_first_word() {
    let (mut app, _intents) = connected();
    type_text(&mut app, "/goal ship it");
    let names: Vec<_> = app
        .slash_matches()
        .into_iter()
        .map(|row| row.name)
        .collect();
    assert_eq!(names, ["goal"]);

    let (mut app, _intents) = connected();
    type_text(&mut app, "/zzz now");
    press(&mut app, "enter");
    assert_eq!(app.notice.as_deref(), Some("unknown command: /zzz now"));
    assert_eq!(app.tabs[0].input.text(), "/zzz now");
}

#[test]
fn goal_alone_waits_for_its_objective() {
    let (mut app, intents) = connected();
    type_text(&mut app, "/goal");
    press(&mut app, "enter");
    assert!(sent(&intents).is_empty());
    assert_eq!(app.tabs[0].input.text(), "/goal ");
    assert_eq!(app.slash, Some(0));

    type_text(&mut app, "ship it");
    press(&mut app, "enter");
    let goal = Intent::SetGoal {
        tab: app.tabs[0].id,
        session: None,
        agent: app.tabs[0].agent_id.clone(),
        objective: "ship it".to_string(),
    };
    assert_eq!(sent(&intents), [goal]);
    assert!(app.tabs[0].starting);
    assert!(!app.tabs[0].following);
    assert!(app.tabs[0].input.is_empty());
    assert_eq!(app.slash, None);
}

#[test]
fn a_line_break_after_a_command_starts_its_argument() {
    let (mut app, intents) = connected();
    type_text(&mut app, "/goal");
    press(&mut app, "shift-enter");
    type_text(&mut app, "ship it");
    press(&mut app, "enter");
    let goal = Intent::SetGoal {
        tab: app.tabs[0].id,
        session: None,
        agent: app.tabs[0].agent_id.clone(),
        objective: "ship it".to_string(),
    };
    assert_eq!(sent(&intents), [goal]);
}

#[test]
fn a_paste_into_an_open_command_is_its_argument() {
    let (mut app, intents) = connected();
    let (tab, agent) = (app.tabs[0].id, app.tabs[0].agent_id.clone());
    type_text(&mut app, "/goal");
    press(&mut app, "enter");
    app.handle(Event::Paste("ship\nit".to_string()));
    press(&mut app, "enter");
    let goal = Intent::SetGoal {
        tab,
        session: None,
        agent: agent.clone(),
        objective: "ship\nit".to_string(),
    };
    assert_eq!(sent(&intents), [goal]);

    let (mut app, intents) = connected();
    type_slash(&mut app, "/commit ");
    app.handle(Event::Paste("fix\nthe bug".to_string()));
    press(&mut app, "enter");
    let skill = Intent::SendSkill {
        tab,
        session: None,
        agent: agent.clone(),
        skill: "commit".to_string(),
        text: "fix\nthe bug".to_string(),
        images: Vec::new(),
    };
    assert_eq!(sent(&intents), [skill]);
}

#[test]
fn a_pasted_slash_command_opens_the_list_and_runs() {
    let (mut app, intents) = connected();
    let read = Intent::ReadSkills {
        agent: app.tabs[0].agent_id.clone(),
    };
    app.handle(Event::Paste("/new".to_string()));
    assert_eq!(app.slash, Some(0));
    assert_eq!(intents.try_iter().collect::<Vec<_>>(), [read]);
    press(&mut app, "enter");
    assert_eq!(
        app.layers.last().map(|layer| layer.kind),
        Some(LayerKind::Picker)
    );

    let (mut app, intents) = connected();
    let tab = app.tabs[0].id;
    let agent = app.tabs[0].agent_id.clone();
    app.handle(Event::Paste("/goal ship it".to_string()));
    assert_eq!(
        intents.try_iter().collect::<Vec<_>>(),
        [Intent::ReadSkills {
            agent: agent.clone()
        }]
    );
    press(&mut app, "enter");
    assert_eq!(
        sent(&intents),
        [Intent::SetGoal {
            tab,
            session: None,
            agent: agent.clone(),
            objective: "ship it".to_string(),
        }]
    );

    let (mut app, intents) = connected();
    app.handle(Event::Paste("plain text".to_string()));
    assert_eq!(app.slash, None);
    press(&mut app, "enter");
    assert!(matches!(
        sent(&intents).as_slice(),
        [Intent::Send { text, .. }] if text == "plain text"
    ));
}

#[test]
fn a_refused_goal_or_skill_keeps_its_text() {
    for text in ["/goal ship it", "/commit fix it"] {
        let (mut app, intents) = connected();
        app.tabs[0].starting = true;
        type_slash(&mut app, text);
        press(&mut app, "enter");
        assert_eq!(app.notice.as_deref(), Some(STARTING), "{text}");
        assert_eq!(app.tabs[0].input.text(), text);
        assert!(sent(&intents).is_empty(), "{text}");

        let (mut app, intents) = connected();
        app.apply(Update::Connection(Connection::Lost("gone".to_string())));
        type_slash(&mut app, text);
        press(&mut app, "enter");
        assert_eq!(app.notice.as_deref(), Some("gone"), "{text}");
        assert_eq!(app.tabs[0].input.text(), text);
        assert!(intents.try_recv().is_err(), "a lost source reads no skills");
    }
}

#[test]
fn the_shell_paints_the_board_background() {
    let mut app = App::new(Vim, 132, 36);
    assert_eq!(
        resolved(&app)[(131, 0)].bg,
        ratatui::style::Color::from_u32(0x1e1e1e)
    );
    app.theme = theme::Theme::Light;
    assert_eq!(
        resolved(&app)[(131, 0)].bg,
        ratatui::style::Color::from_u32(0xffffff)
    );
}

/// A connected app on session `s1`, whose turn `t1` runs.
fn running_turn(set: KeySet) -> (App, std::sync::mpsc::Receiver<Intent>) {
    let (mut app, intended) = crate::testing::connected(set, 132, 36);
    app.tabs[0].session = Some("s1".to_string());
    app.apply(Update::Turn {
        session: "s1".to_string(),
        turn: "t1".to_string(),
    });
    (app, intended)
}

fn interrupted(app: &App) -> Intent {
    Intent::Interrupt {
        session: "s1".to_string(),
        agent: app.tabs[0].agent_id.clone(),
        turn: "t1".to_string(),
    }
}

#[test]
fn esc_stops_a_running_turn_once_nothing_is_open() {
    for (set, stop) in [(Regular, "esc"), (Vim, "esc"), (Emacs, "ctrl-g")] {
        let (mut app, intended) = running_turn(set);
        app.mode = Mode::Normal;
        app.push_layer(LayerKind::Jump);
        crate::testing::drain(&intended);
        press(&mut app, stop);
        assert!(app.layers.is_empty(), "{set:?}");
        assert!(sent(&intended).is_empty(), "{set:?}: the bar closes first");
        press(&mut app, stop);
        assert_eq!(sent(&intended), [interrupted(&app)], "{set:?}");
    }
}

#[test]
fn vim_esc_in_insert_goes_to_normal_before_stopping() {
    let (mut app, intended) = running_turn(Vim);
    assert_eq!(app.mode, Mode::Input);
    press(&mut app, "esc");
    assert_eq!(app.mode, Mode::Normal);
    assert!(sent(&intended).is_empty());
    press(&mut app, "esc");
    assert_eq!(sent(&intended), [interrupted(&app)]);
}

/// A connected app on session `s1` showing `prompt`.
fn prompted(app: &mut App, prompt: crate::source::Prompt) {
    app.apply(Update::Prompts {
        session: "s1".to_string(),
        prompts: vec![prompt],
    });
}

fn gate() -> crate::source::Prompt {
    crate::testing::entry("g1", "gate").prompt
}

#[test]
fn a_panel_that_arrives_while_typing_waits_for_f6() {
    let (mut app, intended) = crate::testing::connected(Regular, 132, 36);
    app.tabs[0].session = Some("s1".to_string());
    type_text(&mut app, "hel");
    prompted(&mut app, gate());
    press(&mut app, "1");
    assert_eq!(app.tabs[0].input.text(), "hel1");
    assert!(sent(&intended).is_empty());
    press(&mut app, "f6");
    assert_eq!(app.ctx(), KeyCtx::Panel);
    press(&mut app, "1");
    let dismissed = Intent::Dismiss {
        item: "g1".to_string(),
    };
    assert_eq!(sent(&intended), [dismissed]);
    assert_eq!(app.tabs[0].input.text(), "hel1");
}

#[test]
fn a_panel_that_arrives_on_an_empty_box_takes_the_keys() {
    for set in [Regular, Vim, Emacs] {
        let (mut app, _intended) = crate::testing::connected(set, 132, 36);
        app.tabs[0].session = Some("s1".to_string());
        prompted(&mut app, gate());
        assert_eq!(
            (app.focus, app.ctx()),
            (Pane::Panel, KeyCtx::Panel),
            "{set:?}"
        );
        app.apply(Update::Prompts {
            session: "s1".to_string(),
            prompts: Vec::new(),
        });
        assert_eq!(app.focus, Pane::Agent, "{set:?}: the panel went away");
    }
}

#[test]
fn esc_only_leaves_a_panel_and_d_dismisses_where_it_may() {
    let ask = || crate::testing::entry("g1", "ask").prompt;
    for (set, back) in [(Regular, "esc"), (Vim, "esc"), (Emacs, "ctrl-g")] {
        let (mut app, intended) = crate::testing::connected(set, 132, 36);
        app.tabs[0].session = Some("s1".to_string());
        prompted(&mut app, ask());
        let row = status_row(&app);
        assert!(
            row.contains("d dismiss") && row.contains(&format!("{back} back")),
            "{set:?}: {row}"
        );
        press(&mut app, back);
        assert!(sent(&intended).is_empty(), "{set:?}: esc sends nothing");
        assert_eq!(app.focus, Pane::Agent, "{set:?}");

        press(&mut app, "f6");
        assert_eq!(app.focus, Pane::Panel, "{set:?}");
        press(&mut app, "d");
        let dismissed = Intent::Dismiss {
            item: "g1".to_string(),
        };
        assert_eq!(sent(&intended), [dismissed], "{set:?}");

        let must = crate::source::Prompt {
            dismissable: false,
            ..ask()
        };
        prompted(&mut app, must);
        app.focus_pane(Pane::Panel);
        assert!(!status_row(&app).contains("d dismiss"), "{set:?}");
        press(&mut app, "d");
        assert!(sent(&intended).is_empty(), "{set:?}");

        prompted(&mut app, gate());
        app.focus = Pane::Panel;
        let row = status_row(&app);
        assert!(
            !row.contains("d dismiss") && row.contains(&format!("{back} back")),
            "{set:?}: {row}"
        );
        press(&mut app, "d");
        assert!(sent(&intended).is_empty(), "{set:?}: a gate has no d");
        press(&mut app, back);
        assert!(sent(&intended).is_empty(), "{set:?}");
        assert_eq!(app.focus, Pane::Agent, "{set:?}");
    }
}

#[test]
fn d_types_in_the_message_box_under_a_prompt() {
    for set in [Regular, Vim, Emacs] {
        let (mut app, intended) = crate::testing::connected(set, 132, 36);
        app.tabs[0].session = Some("s1".to_string());
        type_text(&mut app, "x");
        prompted(&mut app, crate::testing::entry("g1", "ask").prompt);
        assert_eq!(app.focus, Pane::Agent, "{set:?}");
        app.mode = Mode::Input;
        press(&mut app, "d");
        assert_eq!(app.tabs[0].input.text(), "xd", "{set:?}");
        assert!(sent(&intended).is_empty(), "{set:?}");
    }
}

#[test]
fn a_digit_picks_that_option() {
    let options = crate::source::Answer::Choose {
        options: vec!["stable".to_string(), "beta".to_string()],
        multi_select: false,
        free_text: false,
        skip: false,
    };
    let question = crate::source::Prompt {
        answer: options,
        ..gate()
    };
    let picked = |picks| Intent::Reply {
        item: "g1".to_string(),
        text: String::new(),
        picks,
    };
    for set in [Regular, Vim, Emacs] {
        let (mut app, intended) = crate::testing::connected(set, 132, 36);
        app.tabs[0].session = Some("s1".to_string());
        prompted(&mut app, question.clone());
        press(&mut app, "3 2");
        assert_eq!(sent(&intended), [picked(vec![1])], "{set:?}");

        let entry = crate::source::MailboxEntry {
            prompt: question.clone(),
            ..crate::testing::entry("g1", "ask")
        };
        let (mut app, intended) = crate::testing::with_mailbox(set, (132, 36), vec![entry]);
        app.show_item(0);
        crate::testing::drain(&intended);
        press(&mut app, "1");
        assert_eq!(sent(&intended), [picked(vec![0])], "{set:?}: the item");
    }
}

#[test]
fn regular_search_steps_with_enter_and_shift_enter() {
    let mut app = App::new(Regular, 132, 36);
    app.tabs[0].lines = numbered(40);
    let before = app.tabs[0].scroll;
    press(&mut app, "ctrl-f");
    type_text(&mut app, "message 3");
    let current = |app: &App| app.search.as_ref().map(|search| search.current);
    assert_eq!(current(&app), Some(0));
    press(&mut app, "enter");
    assert_eq!(current(&app), Some(1));
    press(&mut app, "shift-enter");
    assert_eq!(current(&app), Some(0));
    let on_match = app.tabs[0].scroll;
    assert_ne!(on_match, before, "the match is scrolled to");
    press(&mut app, "esc");
    assert_eq!(app.search, None);
    assert_eq!(app.tabs[0].scroll, on_match, "esc closes on the match");
}

#[test]
fn f1_opens_the_jump_bar_in_every_set() {
    for set in [Regular, Vim, Emacs] {
        let mut app = App::new(set, 132, 36);
        press(&mut app, "f1");
        assert_eq!(kinds(&app), [LayerKind::Jump], "{set:?}");
    }
}

#[test]
fn f6_and_shift_f6_walk_the_panes_both_ways() {
    let (mut app, _intended) = crate::testing::connected(Regular, 132, 36);
    app.sessions = crate::sample::sessions();
    app.tabs[0].session = Some("s1".to_string());
    app.tabs[0].sidebar = true;
    type_text(&mut app, "draft");
    prompted(&mut app, gate());
    let mut walked = Vec::new();
    for _ in 0..4 {
        press(&mut app, "f6");
        walked.push(app.focus);
    }
    use Pane::{Agent, Panel, Sessions, Sidebar};
    assert_eq!(walked, [Panel, Sidebar, Sessions, Agent]);
    walked.clear();
    for _ in 0..4 {
        press(&mut app, "shift-f6");
        walked.push(app.focus);
    }
    assert_eq!(walked, [Sessions, Sidebar, Panel, Agent]);
}

/// The status row's text, from its first column.
fn status_row(app: &App) -> String {
    let panes = app.panes().expect("a shell");
    let row = &screen(app)[usize::from(panes.status.y)];
    row.chars().skip(usize::from(panes.status.x)).collect()
}

#[test]
fn the_status_row_spells_keys_per_set() {
    let mut app = App::new(Regular, 132, 36);
    app.tabs[0].welcome = false;
    assert!(
        status_row(&app).starts_with("ctrl-p jump   ctrl-o sessions   F6 next pane   ? keys"),
        "{}",
        status_row(&app)
    );
    let mut app = App::new(Vim, 132, 36);
    app.tabs[0].welcome = false;
    press(&mut app, "esc");
    let normal = "NORMAL   i type   j k scroll   / search   ? keys";
    assert!(status_row(&app).starts_with(normal), "{}", status_row(&app));
    let (row, column) = find(&screen(&app), normal).expect("the row");
    let mode = buffer(&app)[(column, row)].clone();
    assert_eq!(mode.fg, theme::DEFAULT);
    assert!(mode.modifier.contains(ratatui::style::Modifier::BOLD));
    let (row, column) = find(&screen(&app), "i type").expect("a hint");
    let buf = buffer(&app);
    assert_eq!(buf[(column, row)].fg, theme::DEFAULT, "the key");
    assert_eq!(buf[(column + 2, row)].fg, theme::SUBTLE, "the action");
    press(&mut app, "i");
    assert!(status_row(&app).starts_with("INSERT   esc normal   enter send   ctrl-p jump"));
    let mut app = App::new(Emacs, 132, 36);
    app.tabs[0].welcome = false;
    let emacs = "ctrl-x o next pane   alt-x jump   ctrl-x ? keys";
    assert!(status_row(&app).starts_with(emacs), "{}", status_row(&app));
}

#[test]
fn the_status_row_adds_stop_while_a_turn_runs() {
    for (set, row) in [
        (Regular, "esc stop   ctrl-p jump"),
        (Vim, "NORMAL   s stop   i type"),
        (Emacs, "ctrl-g stop   ctrl-x o next pane"),
    ] {
        let (mut app, _intended) = running_turn(set);
        app.mode = Mode::Normal;
        assert!(status_row(&app).starts_with(row), "{}", status_row(&app));
    }
}

#[test]
fn the_status_row_names_a_panels_keys() {
    let (mut app, _intended) = crate::testing::connected(Emacs, 132, 36);
    app.tabs[0].session = Some("s1".to_string());
    prompted(&mut app, gate());
    assert!(status_row(&app).starts_with("1 allow   ctrl-g back"));
    let ask = crate::testing::entry("a1", "ask").prompt;
    prompted(&mut app, ask);
    assert!(status_row(&app).starts_with("1 ok   d dismiss   ctrl-g back"));
    let choose = |multi_select| crate::source::Prompt {
        answer: crate::source::Answer::Choose {
            options: vec!["a".to_string(), "b".to_string()],
            multi_select,
            free_text: false,
            skip: false,
        },
        dismissable: false,
        ..crate::testing::entry("q1", "ask").prompt
    };
    prompted(&mut app, choose(false));
    assert!(status_row(&app).starts_with("1-2 choose   ctrl-g back"));
    prompted(&mut app, choose(true));
    let several = "1-2 pick   enter send   ctrl-g back";
    assert!(
        status_row(&app).starts_with(several),
        "{}",
        status_row(&app)
    );
    let worded = crate::source::Prompt {
        answer: crate::source::Answer::Choose {
            options: vec!["a".to_string(), "b".to_string()],
            multi_select: false,
            free_text: true,
            skip: false,
        },
        ..choose(false)
    };
    prompted(&mut app, worded);
    let worded_keys = "1-3 choose   ctrl-g back";
    assert!(
        status_row(&app).starts_with(worded_keys),
        "{}",
        status_row(&app)
    );

    let entries = vec![
        crate::testing::entry("i1", "ask"),
        crate::testing::entry("i2", "ask"),
    ];
    let (mut app, _intended) = crate::testing::with_mailbox(Regular, (132, 36), entries);
    app.show_item(0);
    let item = "1 ok   o open session   ] [ next, previous   esc close";
    assert!(status_row(&app).starts_with(item), "{}", status_row(&app));

    let asking = |id| crate::source::MailboxEntry {
        prompt: crate::testing::asking(id),
        ..crate::testing::entry(id, "ask")
    };
    let entries = vec![asking("i1"), asking("i2")];
    let (mut app, _intended) = crate::testing::with_mailbox(Regular, (132, 36), entries);
    app.show_item(0);
    let words = "type your answer   ] [ next, previous   esc close";
    assert!(status_row(&app).starts_with(words), "{}", status_row(&app));
}

#[test]
fn a_focused_panel_carries_the_bar() {
    let app = with_sample_session(App::new(Regular, 132, 36));
    assert_eq!(app.focus, Pane::Panel);
    let s = screen(&app);
    let (row, column) = find(&s, "Allow Engineer to run").expect("the gate");
    let buf = buffer(&app);
    assert_eq!(buf[(column - 2, row)].symbol(), draw::FOCUS_BAR);
    let (row, _) = find(&s, "> ").expect("the message box");
    assert_ne!(buf[(column - 2, row)].symbol(), draw::FOCUS_BAR);
}

#[test]
fn mailbox_item_brackets_work_in_every_set() {
    let asking = |id| crate::source::MailboxEntry {
        prompt: crate::testing::asking(id),
        ..crate::testing::entry(id, "ask")
    };
    let acks = || {
        vec![
            crate::testing::entry("i1", "ask"),
            crate::testing::entry("i2", "ask"),
        ]
    };
    for set in [Regular, Vim, Emacs] {
        for entries in [acks(), vec![asking("i1"), asking("i2")]] {
            let (mut app, _intended) = crate::testing::with_mailbox(set, (132, 36), entries);
            app.show_item(0);
            press(&mut app, "]");
            assert_eq!(app.shown_item.as_deref(), Some("i2"), "{set:?}");
            press(&mut app, "[");
            assert_eq!(app.shown_item.as_deref(), Some("i1"), "{set:?}");
            assert!(app.tabs[0].input.is_empty(), "{set:?}");
        }
    }
}

/// "esc stop" shows exactly where esc stops a turn: a docked subagent view closes first.
#[test]
fn esc_stop_shows_only_where_esc_stops_the_turn() {
    let stop = |session: &str, turn: &str| Intent::Interrupt {
        session: session.to_string(),
        agent: "local:default".to_string(),
        turn: turn.to_string(),
    };
    for (set, esc) in [(Regular, "esc"), (Emacs, "ctrl-g")] {
        let (mut app, intents) = with_subagents();
        app.keymap = Keymap::new(set);
        press(&mut app, "ctrl-up up enter");
        for (session, turn) in [("s1", "t0"), ("c1", "t1")] {
            app.apply(Update::Turn {
                session: session.to_string(),
                turn: turn.to_string(),
            });
        }
        sent(&intents);
        let hint = format!("{esc} stop");
        let hinted = status_row(&app).contains(&hint);
        press(&mut app, esc);
        let stopped = sent(&intents).contains(&stop("c1", "t1"));
        assert_eq!(hinted, stopped, "{set:?}: the subagent view");
        assert!(
            status_row(&app).contains(&hint),
            "{set:?}: {}",
            status_row(&app)
        );
        press(&mut app, esc);
        assert_eq!(
            sent(&intents),
            [stop("s1", "t0")],
            "{set:?}: the tab's turn"
        );
    }
}

#[test]
fn the_mailbox_list_opens_a_session_and_esc_leaves_it() {
    let open = || Intent::Open {
        session: "flaky recovery test".to_string(),
        agent: "Reviewer".to_string(),
    };
    for (set, list, esc, row) in [
        (
            Regular,
            "ctrl-y",
            "esc",
            "up/down move   enter answer   o open session   esc back",
        ),
        (
            Vim,
            "g m",
            "esc",
            "NORMAL   j/k move   enter answer   o open session   esc back",
        ),
        (
            Emacs,
            "ctrl-x m",
            "ctrl-g",
            "ctrl-n/ctrl-p move   enter answer   o open session   ctrl-g back",
        ),
    ] {
        let entries = vec![
            crate::testing::entry("i1", "ask"),
            crate::testing::entry("i2", "ask"),
        ];
        let (mut app, intended) = crate::testing::with_mailbox(set, (132, 36), entries);
        app.tabs[0].session = Some("s1".to_string());
        app.apply(Update::Turn {
            session: "s1".to_string(),
            turn: "t1".to_string(),
        });
        app.mode = Mode::Normal;
        press(&mut app, list);
        assert!(
            status_row(&app).starts_with(row),
            "{set:?}: {}",
            status_row(&app)
        );
        press(&mut app, esc);
        assert_eq!(sent(&intended), [], "{set:?}: esc stops nothing");
        assert_eq!(app.focus, Pane::Agent, "{set:?}");
        press(&mut app, list);
        press(&mut app, "o");
        assert_eq!(sent(&intended), [open()], "{set:?}");

        let entries = vec![crate::testing::entry("i1", "ask")];
        let (mut app, intended) = crate::testing::with_mailbox(set, (45, 21), entries);
        app.mode = Mode::Normal;
        press(&mut app, list);
        assert_eq!(kinds(&app), [LayerKind::Sessions], "{set:?}");
        press(&mut app, "o");
        assert_eq!(sent(&intended), [open()], "{set:?}: the list as a layer");
    }
}

/// Switching to a tab whose prompt shows is the panel appearing: an empty box gives it the keys.
#[test]
fn switching_to_a_tab_that_asks_focuses_its_panel_over_an_empty_box() {
    let other = session_row("pack review notes");
    let mut app = with_sample_session(App::new(Regular, 132, 36));
    app.open_session(other);
    app.open_session(crate::sample::START_SESSION);
    assert_eq!(app.focus, Pane::Panel);
    type_text(&mut app, "hel");
    app.open_session(other);
    app.open_session(crate::sample::START_SESSION);
    assert_eq!(app.focus, Pane::Agent, "a draft keeps the keys");
}

#[test]
fn the_default_agent_is_the_first_ready_one() {
    let (mut app, _intents) = crate::testing::connected(Vim, 132, 36);
    let agents = crate::sample::agents();
    let researcher = agents.iter().find(|agent| agent.name == "Researcher");
    let reviewer = agents.iter().find(|agent| agent.name == "Reviewer");
    let listed: Vec<Agent> = [researcher, reviewer]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    assert_eq!(listed[0].ready, crate::source::Readiness::SignedOut);

    app.apply(Update::Agents(listed));
    let index = app.push_tab(Tab::new_session());

    assert_eq!(app.tabs[0].agent, "Reviewer", "the starter tab");
    assert_eq!(app.tabs[index].agent, "Reviewer", "a new tab");
}

#[test]
fn the_header_shows_the_agents_model() {
    let app = with_sample_session(App::new(Vim, 132, 36));
    let s = screen(&app);
    let (y, x) = find(&s, "sonnet 5.5").expect("the model");
    assert!(
        s[usize::from(y)].contains("cli ux"),
        "{}",
        s[usize::from(y)]
    );
    assert_eq!(buffer(&app)[(x, y)].fg, theme::DEFAULT);
}

#[test]
fn picking_a_signed_out_agent_opens_accounts() {
    let mut app = App::new(Vim, 132, 36);
    app.push_layer(LayerKind::Picker);
    type_text(&mut app, "researcher");
    press(&mut app, "enter");
    assert_eq!(kinds(&app), [LayerKind::Menu(MenuId::Accounts)]);
    assert_eq!(app.tabs.len(), 1, "no session opens");
}

#[test]
fn picking_an_unavailable_agent_says_why_and_opens_nothing() {
    let mut app = App::new(Vim, 132, 36);
    let why = "inference backend is not configured".to_string();
    app.agents[1].ready = crate::source::Readiness::Unavailable(why);
    app.push_layer(LayerKind::Picker);
    type_text(&mut app, "reviewer");
    press(&mut app, "enter");
    assert!(app.layers.is_empty());
    assert_eq!(app.tabs.len(), 1, "no session opens");
    assert_eq!(
        app.notice.as_deref(),
        Some("Reviewer cannot run: inference backend is not configured")
    );
}

#[test]
fn a_signed_out_agent_given_at_start_falls_back_to_the_default() {
    let (mut app, intents) = crate::testing::connected(Vim, 132, 36);
    app.apply(Update::Agents(crate::sample::agents()));

    app.apply(Update::Begin {
        agent: Some("Researcher".to_string()),
        prompt: Some("hello".to_string()),
    });

    assert_eq!(agent_of(&app.tabs[0]), ("Engineer", "Engineer"));
    assert_eq!(
        app.notice.as_deref(),
        Some("Researcher is signed out; using Engineer")
    );
    let sent = sent(&intents);
    assert!(
        matches!(&sent[..], [Intent::Send { agent, .. }] if agent == "Engineer"),
        "{sent:?}"
    );
}

#[test]
fn nothing_ticks_while_idle() {
    assert_eq!(App::new(Vim, 132, 36).tick_every(), None);
}

fn running_tool() -> App {
    use super::transcript::{Tool, ToolState};
    let mut app = App::new(Vim, 132, 36);
    app.tabs[0].lines = vec![Tool {
        verb: "run".to_string(),
        subject: "ls".to_string(),
        state: ToolState::Running,
        since: None,
        reason: None,
    }
    .line(None)];
    app
}

#[test]
fn a_running_tool_ticks_every_100ms() {
    use std::time::Duration;
    assert_eq!(
        running_tool().tick_every(),
        Some(Duration::from_millis(100))
    );
}

#[test]
fn without_motion_it_ticks_each_second() {
    use std::time::Duration;
    let mut app = running_tool();
    app.motion = false;
    assert_eq!(app.tick_every(), Some(Duration::from_secs(1)));
}

#[test]
fn opening_a_session_shows_the_fill_then_still_waiting() {
    use std::time::Duration;
    let (mut app, _intents) = crate::testing::connected(Vim, 132, 36);
    app.sessions = crate::sample::sessions();
    enter_on_session(&mut app, "flaky");
    assert_eq!(app.tick_every(), Some(Duration::from_millis(60)));
    let since = app.tabs[0].opening.expect("the open started the fill");
    app.tick(since);
    let shown = screen(&app);
    assert!(find(&shown, "Opening flaky").is_some(), "{shown:#?}");
    assert_eq!(find(&shown, "still waiting"), None);
    app.tick(since + Duration::from_secs(8));
    assert!(find(&screen(&app), "still waiting").is_some());

    app.apply(Update::Opened {
        session: "flaky recovery test".to_string(),
        lines: sample_chat(),
    });
    assert_eq!(app.tabs[0].opening, None);
    assert_eq!(find(&screen(&app), "Opening flaky"), None);
}

#[test]
fn a_failed_open_clears_the_loader_and_says_why() {
    let (mut app, _intents) = crate::testing::connected(Vim, 132, 36);
    app.sessions = crate::sample::sessions();
    enter_on_session(&mut app, "flaky");
    assert!(app.tabs[0].opening.is_some());

    app.apply(Update::OpenFailed {
        session: "flaky recovery test".to_string(),
        message: "the transcript is unreadable".to_string(),
    });

    assert_eq!(app.tabs[0].opening, None);
    assert_eq!(app.notice.as_deref(), Some("the transcript is unreadable"));
    assert_eq!(app.tick_every(), None);
}

#[test]
fn a_tab_stashed_while_opening_comes_back_without_the_loader() {
    let (studio, rack) = (node("studio", true), node("rack-7", false));
    let (mut app, _intents) = connected();
    app.apply(Update::Node(studio.clone()));
    app.tabs[0].session = Some("s1".to_string());
    app.tabs[0].opening = Some(Instant::now());
    app.apply(Update::Node(rack));
    app.apply(Update::Node(studio));
    assert_eq!(app.tabs[0].opening, None);
}

#[test]
fn an_open_nobody_can_serve_fails_its_session() {
    let open = Intent::Open {
        session: "s1".to_string(),
        agent: "Engineer".to_string(),
    };
    assert!(matches!(
        open.unsent_submission(),
        Some(Update::OpenFailed { session, .. }) if session == "s1"
    ));
}

fn first_run() -> App {
    let mut app = App::new(Regular, 132, 36);
    app.sessions.clear();
    app.mailbox.clear();
    app
}

#[test]
fn first_run_welcome_lists_agents_and_things_to_try() {
    let s = screen(&first_run());
    assert!(shows_words(&s, "YOUR AGENTS"));
    assert!(shows_words(
        &s,
        "› Engineer sonnet 5.5 via ChatGPT writes and changes code"
    ));
    assert!(shows_words(
        &s,
        "Researcher signed out of Claude reads docs and the web ctrl-p sign in"
    ));
    assert!(shows_words(&s, "TRY"));
    assert!(shows_words(&s, "have Reviewer check it"));
    assert_eq!(find(&s, "▀▀▀").map(|(_, column)| column), Some(4));
}

#[test]
fn returning_welcome_has_the_hint_instead_of_try() {
    let s = screen(&App::new(Regular, 132, 36));
    assert!(shows_words(&s, "YOUR AGENTS"));
    assert_eq!(find(&s, "TRY"), None);
    assert!(shows_words(&s, "tab switches it."));
    assert_eq!(find(&s, "▀▀▀").map(|(_, column)| column), Some(30));
}

#[test]
fn a_bound_welcome_session_drops_the_agent_switch_hint() {
    let mut app = App::new(Regular, 132, 36);
    app.tabs[0].session = Some("s1".to_string());
    let s = screen(&app);
    assert!(shows_words(&s, "Messages go to the agent picked above."));
    assert_eq!(find(&s, "tab switches it."), None);
}

#[test]
fn a_long_unavailable_reason_keeps_the_welcome_columns_aligned() {
    let mut app = first_run();
    let long = format!("cannot run because {} and the rest", "x".repeat(100));
    app.agents[1].ready = Readiness::Unavailable(long.clone());
    let s = screen(&app);
    let clipped = crate::app::transcript::clip(&long, UNAVAILABLE_REASON_COLUMNS);
    assert!(shows_words(&s, &clipped), "{s:#?}");
    assert!(!shows_words(&s, &long), "{s:#?}");
    let code = find(&s, "writes and changes code").expect("Engineer's role");
    let review = find(&s, "reviews what Engineer changes").expect("Reviewer's role");
    assert_eq!(code.1, review.1, "both roles start in the same column");
}

#[test]
fn the_welcome_marks_the_first_ready_agent() {
    let mut app = first_run();
    app.agents.swap(0, 2);
    app.tabs[0].set_agent(&app.agents[1]);
    let s = screen(&app);
    assert!(shows_words(&s, "› Engineer"));
    assert_eq!(find(&s, "› Researcher"), None);
}

#[test]
fn tab_on_an_empty_box_switches_to_the_next_ready_agent() {
    let mut app = first_run();
    press(&mut app, "tab");
    let s = screen(&app);
    assert!(shows_words(&s, "with Reviewer"));
    assert!(shows_words(&s, "› Reviewer"));
    press(&mut app, "tab");
    assert_eq!(app.tabs[0].agent, "Engineer");
}

#[test]
fn tab_in_a_typed_box_does_not_switch_agents() {
    let mut app = first_run();
    type_text(&mut app, "hi");
    press(&mut app, "tab");
    assert_eq!(app.tabs[0].agent, "Engineer");
}

#[test]
fn the_welcome_scrolls_away_with_the_conversation() {
    let mut app = first_run();
    type_text(&mut app, "hi");
    app.tabs[0].lines = numbered(40);
    let s = screen(&app);
    assert_eq!(find(&s, "YOUR AGENTS"), None);
}

#[test]
fn the_welcome_stays_above_the_first_message() {
    let mut app = first_run();
    app.tabs[0].lines = numbered(1);
    let s = screen(&app);
    let (welcome, _) = find(&s, "YOUR AGENTS").expect("the welcome");
    let (said, _) = find(&s, &app.tabs[0].lines[0].text).expect("the message");
    assert!(welcome < said, "{s:#?}");
}

#[test]
fn an_existing_session_has_no_welcome() {
    let s = screen(&with_sample_session(App::new(Regular, 132, 36)));
    assert_eq!(find(&s, "YOUR AGENTS"), None);
}

#[test]
fn first_run_has_no_sessions_list() {
    use crate::layout::{layout, Screen};
    let app = first_run();
    let Screen::Shell(panes) = layout(132, 36, app.wanted()) else {
        panic!("fits");
    };
    assert!(panes.sessions.is_none());
}

#[test]
fn the_welcome_status_row_adds_tab_to_every_set() {
    let regular = "enter send   tab agent   ctrl-p jump   ctrl-b sessions   ? keys";
    assert!(status_row(&App::new(Regular, 132, 36)).starts_with(regular));
    assert!(status_row(&first_run()).starts_with("enter send   tab agent   ctrl-p jump   ? keys"));
    let insert = "INSERT   esc normal   enter send   tab agent   ctrl-p jump";
    assert!(status_row(&App::new(Vim, 132, 36)).starts_with(insert));
    let emacs = "tab agent   ctrl-x o next pane   alt-x jump";
    assert!(status_row(&App::new(Emacs, 132, 36)).starts_with(emacs));
}

#[test]
fn a_continued_session_has_no_welcome() {
    let (mut app, _intents) = crate::testing::connected(Regular, 132, 36);
    app.apply(Update::Continue {
        session: "s1".to_string(),
        agent: None,
    });
    let s = screen(&app);
    assert_eq!(find(&s, "YOUR AGENTS"), None, "{s:#?}");
    assert_eq!(app.placeholder(usize::MAX), "Message Engineer");
}

#[test]
fn the_tab_hint_goes_once_the_box_has_text() {
    for set in [Regular, Vim, Emacs] {
        let mut app = App::new(set, 132, 36);
        assert!(status_row(&app).contains("tab agent"), "{set:?}");
        type_text(&mut app, "a");
        assert!(!status_row(&app).contains("tab agent"), "{set:?}");
    }
}

fn waiting_session(entry: MailboxEntry) -> App {
    let mut app = with_sample_session(App::new(Regular, 109, 36));
    app.mailbox.push(MailboxEntry {
        opens: Some(crate::source::ItemSession {
            root: "pack registry login".to_string(),
            agent: "Engineer".to_string(),
            child: None,
        }),
        ..entry
    });
    app
}

#[test]
fn a_finished_item_leaves_its_session_unmarked_and_a_question_marks_it() {
    let app = waiting_session(crate::testing::entry("f", "finished"));
    assert!(app.needing_you().is_empty());
    assert!(!app
        .session_rows()
        .iter()
        .any(|row| row.text.starts_with(" !")));
    assert!(!screen(&app)[1].contains("needs you"));

    let mut asks = crate::testing::entry("q", "ask");
    asks.prompt.answer = crate::source::Answer::Reply;
    let app = waiting_session(asks);
    assert_eq!(app.needing_you(), ["pack registry login"]);
    assert!(app
        .session_rows()
        .iter()
        .any(|row| row.text == " ! pack registry login"));
}

#[test]
fn the_mailbox_list_as_a_layer_shows_the_docked_lists_hints() {
    let entries = vec![crate::testing::entry("i1", "ask")];
    let (mut app, _intended) = crate::testing::with_mailbox(Regular, (80, 24), entries);
    press(&mut app, "ctrl-y");
    assert_eq!(kinds(&app), [LayerKind::Sessions]);
    let row = status_row(&app);
    assert!(
        row.starts_with("up/down move   enter answer   o open session   esc back"),
        "{row}"
    );
}
