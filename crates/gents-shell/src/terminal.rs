use std::collections::VecDeque;
use std::io::{self, stdout, Stdout, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ratatui::backend::Backend;
use ratatui::crossterm::event::{Event, KeyboardEnhancementFlags};
use ratatui::crossterm::{cursor, event, execute, terminal};
use ratatui::Terminal;

use crate::alert::Alerts;
use crate::app::App;
use crate::backend::Screen;
use crate::caret::{self, Caret};
use crate::draw;
use crate::herdr;
use crate::host;
use crate::keys::KeySet;
use crate::resume::{Reporter, Resume};
use crate::session_file::{self, SessionFile, SessionFileInfo};
use crate::source::{Input, Intent, Prefs};

/// The kitty keyboard protocol's least, as Codex asks for it: shift-enter, and cmd with the
/// arrows or backspace, arrive as themselves, and a multiplexer such as herdr encodes them so
/// only for a pane that asked. No event types: each key would also report its release.
const KEYBOARD: KeyboardEnhancementFlags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
    .union(KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS);

pub struct TerminalGuard {
    terminal: Option<Terminal<Screen<Stdout>>>,
}

pub fn enter() -> io::Result<TerminalGuard> {
    enter_cleanup(None)
}

fn enter_cleanup(session_file: Option<std::path::PathBuf>) -> io::Result<TerminalGuard> {
    // `try_init` takes the screen; its own terminal is dropped for one over `Screen`.
    let terminal = ratatui::try_init()
        .and_then(|_| Terminal::new(Screen::new(stdout())))
        .inspect_err(|_| ratatui::restore())?;
    execute!(
        stdout(),
        event::EnableMouseCapture,
        event::EnableBracketedPaste
    )
    .inspect_err(|_| ratatui::restore())?;
    // Pushed without asking, as Codex does: a terminal without the protocol ignores it, and a
    // query waits up to 2 s on one that never answers. Pushed on the alternate screen, whose
    // stack is its own, so it is popped before leaving it. Fails only on the legacy Windows
    // console, which keeps today's keys.
    let _ = execute!(stdout(), event::PushKeyboardEnhancementFlags(KEYBOARD));
    // Runs before the hook `try_init` installed, which leaves the alternate screen.
    let restore_and_report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(path) = &session_file {
            let _ = std::fs::remove_file(path);
        }
        let _ = write_title(&mut stdout(), "");
        let _ = stdout().write_all(caret::RESTORE.as_bytes());
        let _ = execute!(
            stdout(),
            event::DisableMouseCapture,
            event::DisableBracketedPaste,
            cursor::Show,
            event::PopKeyboardEnhancementFlags
        );
        restore_and_report(info);
    }));
    Ok(TerminalGuard {
        terminal: Some(terminal),
    })
}

impl TerminalGuard {
    pub fn terminal(&mut self) -> &mut Terminal<impl Backend<Error = io::Error>> {
        self.terminal.as_mut().expect("present until dropped")
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        // The panic hook has already restored the terminal and printed the message, and
        // anything written now would land after it. `forget` because `Terminal`'s own Drop
        // writes too.
        if std::thread::panicking() {
            std::mem::forget(self.terminal.take());
            return;
        }
        let _ = write_title(&mut stdout(), "");
        let _ = stdout().write_all(caret::RESTORE.as_bytes());
        // `Terminal`'s own Drop may write show-cursor; leaving the alternate screen must be
        // the last thing written.
        drop(self.terminal.take());
        let _ = execute!(
            stdout(),
            event::DisableMouseCapture,
            event::DisableBracketedPaste,
            cursor::Show,
            event::PopKeyboardEnhancementFlags
        );
        ratatui::restore();
    }
}

pub fn run(set: KeySet) -> io::Result<()> {
    let (width, height) = terminal::size()?;
    let (sender, receiver) = mpsc::channel();
    let mut app = App::new(set, width, height);
    app.folder = folder();
    run_app(app, sender, receiver, None, None).map(|_| ())
}

/// `sender` and `receiver` are one channel; the source keeps its own clone of `sender`.
/// Returns the session the center pane showed at quit.
pub fn run_connected(
    prefs: Prefs,
    intents: Sender<Intent>,
    sender: Sender<Input>,
    receiver: Receiver<Input>,
    resume: Option<Resume>,
    session_file: Option<SessionFileInfo>,
) -> io::Result<Option<String>> {
    let (width, height) = terminal::size()?;
    let mut app = App::connected(prefs.keys, width, height, intents);
    app.theme = prefs.theme;
    app.motion = prefs.motion;
    app.side = prefs.side;
    app.folder = folder();
    run_app(app, sender, receiver, resume, session_file)
}

fn folder() -> Option<String> {
    let folder = std::env::current_dir().ok()?;
    let home = std::env::home_dir();
    let shown =
        match home.and_then(|home| folder.strip_prefix(home).ok().map(|rest| rest.to_owned())) {
            Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
            Some(rest) => format!("~/{}", rest.display()),
            None => folder.display().to_string(),
        };
    Some(shown)
}

fn run_app(
    mut app: App,
    sender: Sender<Input>,
    receiver: Receiver<Input>,
    resume: Option<Resume>,
    session_file: Option<SessionFileInfo>,
) -> io::Result<Option<String>> {
    if let Some(info) = &session_file {
        app.graphql = Some(info.graphql.clone());
        app.initial_agent_did = info.agent_did.clone();
    }
    let mut session_file =
        session_file.map(|info| SessionFile::new(&info.home, std::process::id()));
    let cleanup = session_file.as_ref().map(|file| file.path().to_path_buf());
    let mut guard = enter_cleanup(cleanup)?;
    // A plain thread, not the runtime's blocking pool: it stays parked in `read` after quit,
    // and the process must not wait for it.
    thread::Builder::new()
        .name("gents-shell-input".to_string())
        .spawn(move || forward(event::read, sender))?;
    let mut shown_title = None;
    let mut herdr = herdr::Shown::default();
    let mut alerts = Alerts::default();
    let mut caret = Caret::default();
    let tmux = host::tmux();
    let mut reporter = resume
        .zip(host::resume_token())
        .map(|(resume, token)| Reporter::new(resume, token, std::process::id()));
    let shown = run_loop(app, &receiver, |app| {
        sync_title(app, &mut shown_title, &mut stdout())?;
        if let Some(file) = &mut session_file {
            let _ = file.sync(session_file::shown(app), session_file::timestamp);
        }
        let mut drawn = Vec::new();
        guard
            .terminal()
            .draw(|frame| drawn = draw::draw_frame(app, frame))?;
        let mut changes = caret.changes(app);
        changes.push_str(&herdr.changes(&herdr::report(app)));
        changes.push_str(&alerts.changes(app, tmux));
        if let Some(reporter) = &mut reporter {
            changes.push_str(&reporter.changes(app.shown_session(), now()));
        }
        if !changes.is_empty() {
            let mut out = stdout();
            out.write_all(changes.as_bytes())?;
            out.flush()?;
        }
        Ok(drawn)
    })?;
    // Only a deliberate quit ends the loop without an error, and a quit shell is not brought back.
    if let Some(reporter) = &reporter {
        let mut out = stdout();
        out.write_all(reporter.clear(now()).as_bytes())?;
        out.flush()?;
    }
    drop(session_file);
    Ok(shown)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn sync_title(app: &App, shown: &mut Option<String>, out: &mut impl Write) -> io::Result<()> {
    let title = terminal_title(app);
    if shown.as_deref() != Some(title.as_str()) {
        write_title(out, &title)?;
        *shown = Some(title);
    }
    Ok(())
}

fn terminal_title(app: &App) -> String {
    let tab = &app.tabs[app.active];
    match tab.session {
        Some(_) => {
            let title: String = tab.name.chars().filter(|c| !c.is_control()).collect();
            herdr::clip(&title).to_string()
        }
        None => String::new(),
    }
}

fn write_title(out: &mut impl Write, title: &str) -> io::Result<()> {
    write!(out, "\x1b]2;{title}\x07")?;
    out.flush()
}

/// Sends each event until a read fails, then sends that failure last.
fn forward<R>(mut read: R, sender: Sender<Input>)
where
    R: FnMut() -> io::Result<Event>,
{
    loop {
        let (input, failed) = match read() {
            Ok(event) => (Input::Terminal(event), false),
            Err(error) => (Input::TerminalError(error), true),
        };
        if sender.send(input).is_err() || failed {
            return;
        }
    }
}

/// Updates `app`'s rendered-prompt guard after a frame draws `drawn`, matching
/// `tla/ApprovalKeyGuard.tla`: if non-inert terminal input arrived before or
/// during the render, narrow the guard to `last_drawn ∩ drawn` and schedule a
/// follow-up redraw while still advancing `last_drawn` to `drawn`.
fn finish_render(
    app: &mut App,
    drawn: Vec<String>,
    last_drawn: &mut Vec<String>,
    pending: &mut VecDeque<Input>,
    receiver: &Receiver<Input>,
    needs_mark: &mut bool,
) {
    pending.extend(receiver.try_iter());
    if pending
        .iter()
        .any(|input| matches!(input, Input::Terminal(_)) && !inert(input))
    {
        let kept = last_drawn
            .iter()
            .filter(|id| drawn.contains(id))
            .cloned()
            .collect();
        app.set_rendered_prompts(kept);
        *needs_mark = true;
    } else {
        app.set_rendered_prompts(drawn.clone());
        *needs_mark = false;
    }
    *last_drawn = drawn;
}

/// Takes every queued input, then renders once if any could change the screen: a render costs
/// a pass over the transcript, and the terminal reports each mouse move. While the screen
/// changes with time alone, a tick with no input renders too. Ends on quit with the session the
/// center pane shows, or with a failed terminal read.
fn run_loop<F>(
    mut app: App,
    receiver: &Receiver<Input>,
    mut render: F,
) -> io::Result<Option<String>>
where
    F: FnMut(&App) -> io::Result<Vec<String>>,
{
    let mut pending = VecDeque::new();
    let mut last_drawn = Vec::new();
    let mut needs_mark = false;
    app.tick(Instant::now());
    let drawn = render(&app)?;
    finish_render(
        &mut app,
        drawn,
        &mut last_drawn,
        &mut pending,
        receiver,
        &mut needs_mark,
    );
    loop {
        let first = match pending.pop_front() {
            Some(input) => Some(input),
            None => {
                let tick = app.tick_every();
                let tick = tick.or(app.waiting().then_some(Duration::from_secs(1)));
                let Ok(first) = next_input(receiver, tick) else {
                    return Err(io::Error::other("the terminal stopped sending input"));
                };
                first
            }
        };
        let mut changed = first.is_none() || needs_mark;
        for input in first
            .into_iter()
            .chain(pending.drain(..))
            .chain(receiver.try_iter())
        {
            changed |= !inert(&input);
            match input {
                Input::Terminal(event) => {
                    app.handle(event);
                    if let Some(text) = app.take_clipboard() {
                        copy(&text)?;
                    }
                }
                Input::Runtime(update) => app.apply(update),
                Input::SwitchNode(node, graphql, intents) => {
                    app.switch_source(node, graphql, intents)
                }
                Input::TerminalError(error) => return Err(error),
            }
            if app.should_quit() {
                return Ok(app.shown_session().map(str::to_owned));
            }
        }
        if changed {
            app.tick(Instant::now());
            let drawn = render(&app)?;
            finish_render(
                &mut app,
                drawn,
                &mut last_drawn,
                &mut pending,
                receiver,
                &mut needs_mark,
            );
        }
    }
}

/// The next input, waiting at most `tick` when one is set; none once it passes.
fn next_input(
    receiver: &Receiver<Input>,
    tick: Option<Duration>,
) -> Result<Option<Input>, mpsc::RecvError> {
    let Some(tick) = tick else {
        return receiver.recv().map(Some);
    };
    match receiver.recv_timeout(tick) {
        Ok(input) => Ok(Some(input)),
        Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(mpsc::RecvError),
    }
}

/// Inputs `App::handle` ignores: pointer motion, drags and releases of other buttons than the
/// left, and key releases.
fn inert(input: &Input) -> bool {
    use event::{KeyEventKind, MouseButton, MouseEventKind};
    match input {
        Input::Terminal(Event::Mouse(mouse)) => match mouse.kind {
            MouseEventKind::Drag(button) | MouseEventKind::Up(button) => {
                button != MouseButton::Left
            }
            kind => kind == MouseEventKind::Moved,
        },
        Input::Terminal(Event::Key(key)) => key.kind != KeyEventKind::Press,
        _ => false,
    }
}

/// OSC 52: the terminal puts `text` on the system clipboard.
fn copy(text: &str) -> io::Result<()> {
    let mut out = stdout();
    write!(out, "\x1b]52;c;{}\x07", base64(text.as_bytes()))?;
    out.flush()
}

pub(crate) fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let bits = chunk.iter().enumerate().fold(0u32, |bits, (at, &byte)| {
            bits | u32::from(byte) << (16 - 8 * at)
        });
        for at in 0..4 {
            match at <= chunk.len() {
                true => out.push(char::from(ALPHABET[(bits >> (18 - 6 * at) & 63) as usize])),
                false => out.push('='),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::KeySet::Vim;
    use crate::source::Update;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn ctrl_c() -> Input {
        Input::Terminal(Event::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )))
    }

    /// `gents` names the session to pick up again from what the center pane shows at quit.
    #[test]
    fn quitting_returns_the_session_the_center_pane_shows() {
        let quit = |app: App| {
            let (sender, receiver) = mpsc::channel();
            sender.send(ctrl_c()).unwrap();
            sender.send(ctrl_c()).unwrap();
            run_loop(app, &receiver, |app| Ok(draw::rendered_prompts(app)))
                .expect("ctrl-c twice quits")
        };
        let mut shown = App::new(Vim, 80, 24);
        shown.apply(Update::Continue {
            session: "s1".to_string(),
            agent: None,
        });
        assert_eq!(quit(shown).as_deref(), Some("s1"));
        assert_eq!(quit(App::new(Vim, 80, 24)), None);
    }

    #[test]
    fn base64_matches_known_vectors() {
        let vectors = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("key:1", "a2V5OjE="),
        ];
        for (text, encoded) in vectors {
            assert_eq!(base64(text.as_bytes()), encoded, "{text:?}");
        }
    }

    #[test]
    fn a_continued_sessions_name_titles_the_terminal_before_its_transcript_arrives() {
        let mut app = App::new(Vim, 80, 24);
        app.apply(Update::Continue {
            session: "s1".to_string(),
            agent: None,
        });
        app.apply(Update::Named {
            session: "s1".to_string(),
            name: "📖 READ: Investigate note create batch write stall".to_string(),
        });
        let mut out = Vec::new();
        sync_title(&app, &mut None, &mut out).unwrap();
        assert_eq!(
            out,
            "\x1b]2;📖 READ: Investigate note create batch write stall\x07".as_bytes()
        );
    }

    #[test]
    fn the_terminal_title_names_the_active_session_and_clears_without_one() {
        let mut app = App::new(Vim, 80, 24);
        app.tabs[0].session = Some("s1".to_string());
        app.tabs[0].name = "gents\nbuild\u{7}".to_string();
        assert_eq!(terminal_title(&app), "gentsbuild");

        let mut written = Vec::new();
        write_title(&mut written, &terminal_title(&app)).unwrap();
        assert_eq!(written, b"\x1b]2;gentsbuild\x07");

        app.tabs[0].name = "review".to_string();
        let mut written = Vec::new();
        write_title(&mut written, &terminal_title(&app)).unwrap();
        assert_eq!(written, b"\x1b]2;review\x07");

        app.tabs[0].session = None;
        assert_eq!(terminal_title(&app), "");
        let mut written = Vec::new();
        write_title(&mut written, &terminal_title(&app)).unwrap();
        assert_eq!(written, b"\x1b]2;\x07");
    }

    #[test]
    fn a_long_session_name_is_clipped_to_what_herdr_core_keeps() {
        let mut app = App::new(Vim, 80, 24);
        app.tabs[0].session = Some("s1".to_string());
        app.tabs[0].name = "é".repeat(1500);
        let mut written = Vec::new();
        write_title(&mut written, &terminal_title(&app)).unwrap();
        assert_eq!(
            String::from_utf8(written).unwrap(),
            format!("\x1b]2;{}\x07", "é".repeat(500))
        );
    }

    #[test]
    fn sync_title_writes_only_when_the_active_session_title_changes() {
        let (sender, receiver) = mpsc::channel();
        let mut app = App::new(Vim, 80, 24);
        app.tabs[0].session = Some("s1".to_string());
        app.tabs[0].name = "first".to_string();

        let mut shown = None;
        let mut written = Vec::new();
        let mut renders = 0usize;
        run_loop(app, &receiver, |app| {
            renders += 1;
            sync_title(app, &mut shown, &mut written)?;
            if renders == 1 {
                sender.send(Input::Terminal(Event::FocusGained)).unwrap();
            } else {
                sender.send(ctrl_c()).unwrap();
                sender.send(ctrl_c()).unwrap();
            }
            Ok(draw::rendered_prompts(app))
        })
        .expect("ctrl-c twice quits");
        assert_eq!(renders, 2, "two draws for initial render and focus event");
        assert_eq!(
            String::from_utf8(written.clone()).unwrap(),
            "\x1b]2;first\x07",
            "unchanged redraw must not rewrite the title"
        );

        let mut app = App::new(Vim, 80, 24);
        app.tabs[0].session = Some("s1".to_string());
        app.tabs[0].name = "second".to_string();
        sync_title(&app, &mut shown, &mut written).unwrap();
        app.tabs[0].session = None;
        sync_title(&app, &mut shown, &mut written).unwrap();
        sync_title(&app, &mut shown, &mut written).unwrap();
        assert_eq!(
            String::from_utf8(written).unwrap(),
            "\x1b]2;first\x07\x1b]2;second\x07\x1b]2;\x07"
        );
    }

    fn failure() -> io::Error {
        io::Error::other("the tty went away")
    }

    #[test]
    fn a_read_failure_is_forwarded_and_ends_the_input_thread() {
        let (sender, receiver) = mpsc::channel();
        let mut reads = [Ok(Event::FocusGained), Err(failure())].into_iter();
        forward(
            move || reads.next().expect("no read after a failure"),
            sender,
        );
        assert!(matches!(
            receiver.recv(),
            Ok(Input::Terminal(Event::FocusGained))
        ));
        let Ok(Input::TerminalError(error)) = receiver.recv() else {
            panic!("the failure is forwarded");
        };
        assert_eq!(error.to_string(), "the tty went away");
        assert!(
            receiver.recv().is_err(),
            "the input thread let go of its sender"
        );
    }

    #[test]
    fn a_terminal_read_failure_ends_the_loop_with_its_error() {
        let (sender, receiver) = mpsc::channel();
        sender.send(Input::Terminal(Event::FocusGained)).unwrap();
        sender.send(Input::TerminalError(failure())).unwrap();
        let mut renders = 0;
        let ended = run_loop(App::new(Vim, 80, 24), &receiver, |app| {
            renders += 1;
            Ok(draw::rendered_prompts(app))
        });
        let error = ended.expect_err("the loop ends on the failure");
        assert_eq!(error.to_string(), "the tty went away");
        assert_eq!(renders, 1, "one render before the queued inputs");
        drop(sender);
    }

    #[test]
    fn the_next_input_waits_at_most_a_tick() {
        let (sender, receiver) = mpsc::channel();
        let tick = Some(std::time::Duration::from_millis(1));
        assert!(
            matches!(next_input(&receiver, tick), Ok(None)),
            "the tick passed"
        );
        sender.send(Input::Terminal(Event::FocusGained)).unwrap();
        assert!(matches!(next_input(&receiver, tick), Ok(Some(_))));
        drop(sender);
        assert!(next_input(&receiver, tick).is_err(), "the sender is gone");
    }

    #[test]
    fn a_left_drag_redraws_and_other_motion_does_not() {
        use event::MouseButton::{Left, Right};
        use event::MouseEventKind::{Drag, Moved, Up};
        let at = |kind| {
            Input::Terminal(Event::Mouse(event::MouseEvent {
                kind,
                column: 3,
                row: 3,
                modifiers: event::KeyModifiers::NONE,
            }))
        };
        assert!(!inert(&at(Drag(Left))) && !inert(&at(Up(Left))));
        assert!(inert(&at(Moved)) && inert(&at(Drag(Right))) && inert(&at(Up(Right))));
    }

    #[test]
    fn a_queued_batch_draws_once_and_mouse_motion_draws_nothing() {
        let (sender, receiver) = mpsc::channel();
        let mut sender = Some(sender);
        let moved = || {
            Input::Terminal(Event::Mouse(event::MouseEvent {
                kind: event::MouseEventKind::Moved,
                column: 3,
                row: 3,
                modifiers: event::KeyModifiers::NONE,
            }))
        };
        let mut renders = 0;
        let ended = run_loop(App::new(Vim, 80, 24), &receiver, |app| {
            renders += 1;
            if renders == 1 {
                let sender = sender.as_ref().expect("held until the motion");
                for _ in 0..20 {
                    sender.send(Input::Terminal(Event::FocusGained)).unwrap();
                }
            } else if let Some(sender) = sender.take() {
                for _ in 0..20 {
                    sender.send(moved()).unwrap();
                }
            }
            Ok(draw::rendered_prompts(app))
        });
        let error = ended.expect_err("the loop ends when its input stops");
        assert_eq!(error.to_string(), "the terminal stopped sending input");
        assert_eq!(
            renders, 2,
            "one draw for the 20 queued, none for the motion"
        );
    }

    #[test]
    fn mid_render_keypress_does_not_authorize_preempting_prompt() {
        use crate::source::{Answer, ApprovalChoice, Prompt, Update};

        let (intent_tx, intent_rx) = mpsc::channel();
        let (sender, receiver) = mpsc::channel();
        let mut app = App::connected(KeySet::Regular, 120, 40, intent_tx);
        app.tabs[0].session = Some("s1".to_string());
        let make = |id: &str| Prompt {
            item: id.to_string(),
            kind: "approval".to_string(),
            title: format!("Approve {id}?"),
            summary: None,
            answer: Answer::Approve {
                tool: None,
                always: None,
                diff: false,
            },
        };
        let key_1 =
            || Input::Terminal(Event::Key(event::KeyEvent::from(event::KeyCode::Char('1'))));
        let mut renders = 0;
        run_loop(app, &receiver, |app| {
            renders += 1;
            match renders {
                1 => {
                    // Prompt A arrives first and is drawn on render 2.
                    sender
                        .send(Input::Runtime(Update::GlobalPrompts(vec![make("a")])))
                        .unwrap();
                }
                2 => {
                    // Prompt B preempts A; draw for B happens on render 3.
                    sender
                        .send(Input::Runtime(Update::Prompts {
                            session: "s1".to_string(),
                            prompts: vec![make("b")],
                        }))
                        .unwrap();
                }
                3 => {
                    // A keypress arrives DURING render 3 (before B finished drawing):
                    // must NOT authorize B!
                    sender.send(key_1()).unwrap();
                }
                4 => {
                    // Render 4 completes with no queued terminal input, so B is now
                    // marked rendered. A runtime update wakes the next turn cleanly.
                    sender
                        .send(Input::Runtime(Update::Prompts {
                            session: "s1".to_string(),
                            prompts: vec![make("b")],
                        }))
                        .unwrap();
                }
                5 => {
                    // B is already marked rendered; now key '1' authorizes B.
                    sender.send(key_1()).unwrap();
                }
                _ => {
                    sender.send(ctrl_c()).unwrap();
                    sender.send(ctrl_c()).unwrap();
                }
            }
            Ok(draw::rendered_prompts(app))
        })
        .expect("ctrl-c twice quits");
        let approvals: Vec<_> = intent_rx
            .try_iter()
            .filter(|intent| matches!(intent, Intent::Approve { .. }))
            .collect();
        assert_eq!(
            approvals,
            vec![Intent::Approve {
                item: "b".to_string(),
                choice: ApprovalChoice::Allow,
            }],
            "mid-render keypress must be dropped; only the post-render keypress authorizes b"
        );
    }

    #[test]
    fn consecutive_deferred_frames_do_not_reauthorize_stale_prompt() {
        use crate::source::{Answer, Prompt, Update};

        let (intent_tx, intent_rx) = mpsc::channel();
        let (sender, receiver) = mpsc::channel();
        let mut app = App::connected(KeySet::Regular, 120, 40, intent_tx);
        app.tabs[0].session = Some("s1".to_string());
        let make = |id: &str| Prompt {
            item: id.to_string(),
            kind: "approval".to_string(),
            title: format!("Approve {id}?"),
            summary: None,
            answer: Answer::Approve {
                tool: None,
                always: None,
                diff: false,
            },
        };
        let key_1 =
            || Input::Terminal(Event::Key(event::KeyEvent::from(event::KeyCode::Char('1'))));
        let mut renders = 0;
        run_loop(app, &receiver, |app| {
            renders += 1;
            match renders {
                1 => {
                    // Global prompt A is drawn on render 2.
                    sender
                        .send(Input::Runtime(Update::GlobalPrompts(vec![make("a")])))
                        .unwrap();
                }
                2 => {
                    // Session prompt B preempts A; B draws on render 3.
                    sender
                        .send(Input::Runtime(Update::Prompts {
                            session: "s1".to_string(),
                            prompts: vec![make("b")],
                        }))
                        .unwrap();
                }
                3 => {
                    // Non-inert terminal event arrives during render 3 (deferring mark),
                    // and B clears revealing A before render 4.
                    sender.send(Input::Terminal(Event::FocusGained)).unwrap();
                    sender
                        .send(Input::Runtime(Update::Prompts {
                            session: "s1".to_string(),
                            prompts: Vec::new(),
                        }))
                        .unwrap();
                }
                4 => {
                    // Render 4 draws A while key '1' (pressed seeing B from render 3)
                    // arrives mid-render: must NOT authorize A via stale render-2 guard!
                    sender.send(key_1()).unwrap();
                }
                _ => {
                    sender.send(ctrl_c()).unwrap();
                    sender.send(ctrl_c()).unwrap();
                }
            }
            Ok(draw::rendered_prompts(app))
        })
        .expect("ctrl-c twice quits");
        let approvals: Vec<_> = intent_rx
            .try_iter()
            .filter(|intent| matches!(intent, Intent::Approve { .. }))
            .collect();
        assert!(
            approvals.is_empty(),
            "key pressed while seeing B must not authorize A across consecutive deferred frames: {approvals:?}"
        );
    }
}
