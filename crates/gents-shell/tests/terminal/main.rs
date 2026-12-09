mod flows;
mod pty;

use pty::{Exit, Shell};

const WITH_STTY: &str = r#""$0" "$@"; echo rc=$?; stty -a"#;

fn assert_mouse_off(e: &Exit) {
    for mode in [
        r"\u001b[?1000l",
        r"\u001b[?1002l",
        r"\u001b[?1003l",
        r"\u001b[?1006l",
    ] {
        assert!(e.raw.contains(mode), "{mode}: {}", e.raw);
    }
}

/// Pushed on the alternate screen and popped before leaving it, whose stack is its own.
fn assert_keyboard_popped(e: &Exit) {
    let pushed = e
        .raw
        .find(r"\u001b[>5u")
        .expect("the keyboard flags pushed");
    let popped = e
        .raw
        .rfind(r"\u001b[<1u")
        .expect("the keyboard flags popped");
    let left = e
        .raw
        .rfind(r"\u001b[?1049l")
        .expect("the alternate screen left");
    assert!(pushed < popped && popped < left, "{}", e.raw);
}

fn assert_restored(e: &Exit) {
    assert_mouse_off(e);
    assert_keyboard_popped(e);
    assert!(
        e.raw.contains(r"\u001b]2;\u0007"),
        "terminal title cleared: {}",
        e.raw
    );
    assert!(
        e.raw.contains(r"\u001b[?2004l"),
        "bracketed paste off: {}",
        e.raw
    );
    assert!(!e.alternate_screen);
    assert!(e.cursor_visible);
    assert!(
        e.raw.trim_end().ends_with(r#"\u001b[?1049l"]"#),
        "{}",
        e.raw
    );
}

fn assert_cooked(e: &Exit) {
    assert!(e.text.contains("icanon"), "{}", e.text);
    assert!(!e.text.contains("-icanon"), "{}", e.text);
}

/// In raw mode ctrl-c is a key, not SIGINT: the first says how to quit, the second quits.
#[test]
fn ctrl_c_twice_quits_and_restores_the_terminal() {
    let s = Shell::start(&[], 36, 132);
    s.wait_for_all(&["sample data", "F6 next pane"]);
    s.send("\x03");
    s.wait_for_all(&["ctrl-c again to quit"]);
    s.send("\x03");
    let e = s.finish();
    assert_eq!(e.code, 0);
    assert_restored(&e);
}

#[test]
fn raw_mode_is_off_after_quit() {
    let s = Shell::start_command(
        "sh",
        &["-c", WITH_STTY, &pty::gents_shell(), "--keys", "emacs"],
        &[],
        36,
        132,
    );
    s.wait_for_all(&["ctrl-x o next pane"]);
    s.send("\x18\x03");
    let e = s.finish();
    assert!(e.text.contains("rc=0"), "{}", e.text);
    assert_cooked(&e);
}

#[test]
fn redirected_stdout_exits_2_untouched() {
    let s = Shell::start_command(
        "sh",
        &["-c", r#""$0" >/dev/null; echo rc=$?"#, &pty::gents_shell()],
        &[],
        36,
        132,
    );
    let e = s.finish();
    assert!(e.text.contains("rc=2"), "{}", e.text);
    assert!(e.text.contains("needs a terminal"), "{}", e.text);
    assert!(!e.raw.contains("\\u001b[?1049h"), "{}", e.raw);
}

#[test]
fn panic_child_process() {
    if std::env::var_os("GENTS_SHELL_PANIC_CHILD").is_none() {
        return;
    }
    let mut guard = gents_shell::terminal::enter().unwrap();
    // A frame with no cursor hides it.
    guard.terminal().draw(|_| {}).unwrap();
    // As `panic = "abort"` does: no Drop runs, only the hook.
    std::mem::forget(guard);
    panic!("panic_child_process");
}

#[test]
fn panic_restores_the_terminal() {
    let exe = std::env::current_exe().unwrap();
    let s = Shell::start_command(
        "sh",
        &[
            "-c",
            WITH_STTY,
            exe.to_str().unwrap(),
            "terminal::panic_child_process",
            "--exact",
            "--nocapture",
        ],
        &[("GENTS_SHELL_PANIC_CHILD", "1")],
        36,
        132,
    );
    let e = s.finish();
    assert!(e.text.contains("rc=101"), "{}", e.text);
    assert!(e.text.contains("panicked"), "{}", e.text);
    assert!(
        e.raw.contains(r"\u001b]2;\u0007"),
        "panic hook clears terminal title: {}",
        e.raw
    );
    assert_mouse_off(&e);
    assert_keyboard_popped(&e);
    assert_cooked(&e);
    assert!(!e.alternate_screen);
    assert!(e.cursor_visible);
}
