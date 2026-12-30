use super::strip::StripKey;
use super::transcript::own_item;
use super::*;
use crate::draw::theme;
use crate::keys::KeySet::Regular;
use crate::sample::{Opens, RunState, Running};
use crate::source::{Ending, QueueChange, Queued};
use crate::testing::{buffer, click_text, find, press, request_of, screen, sent, type_text};

/// A connected Regular tab on session `s1` of size `size`, its turn `t0` running.
fn on_turn(size: (u16, u16)) -> (App, std::sync::mpsc::Receiver<Intent>) {
    let (mut app, intents) = crate::testing::connected(Regular, size.0, size.1);
    app.agents = crate::sample::agents();
    app.tabs[0].session = Some("s1".to_string());
    app.apply(Update::Turn {
        session: "s1".to_string(),
        turn: "t0".to_string(),
    });
    (app, intents)
}

/// Sends `text` from the box and returns the identity it went under.
fn send(app: &mut App, intents: &std::sync::mpsc::Receiver<Intent>, text: &str) -> String {
    type_text(app, text);
    press(app, "enter");
    request_of(&sent(intents))
}

fn queued(request: &str, text: &str) -> Queued {
    Queued {
        request_doc_id: format!("doc-{request}"),
        request_id: request.to_string(),
        text: text.to_string(),
        skills: Vec::new(),
        attachments: 0,
        steering: false,
    }
}

fn queue(entries: Vec<Queued>) -> Update {
    Update::Queue {
        session: "s1".to_string(),
        entries,
    }
}

fn accepted(request: &str) -> Update {
    Update::Accepted {
        session: "s1".to_string(),
        request: request.to_string(),
    }
}

fn refused(app: &App, request: &str) -> Update {
    Update::StartFailed {
        tab: app.tabs[0].id,
        message: "refused".to_string(),
        request: Some(request.to_string()),
    }
}

fn worker(name: &str) -> Running {
    Running {
        name: name.to_string(),
        job: format!("{name} job"),
        status: "working".to_string(),
        state: RunState::Working,
        opens: Opens::Agent(format!("c-{name}")),
    }
}

/// How many screen rows show `text`.
fn shown(app: &App, text: &str) -> usize {
    screen(app).iter().filter(|row| row.contains(text)).count()
}

/// The screen row that shows `text`.
fn row_of(app: &App, text: &str) -> u16 {
    find(&screen(app), text)
        .unwrap_or_else(|| panic!("{text}: {:#?}", screen(app)))
        .0
}

/// A message sent during a turn is in one place at a time: its own line until the queue lists
/// it, then a strip row, then its own line again once the queue lets it go, until its row lands.
#[test]
fn a_queued_message_shows_once_wherever_it_is() {
    let (mut app, intents) = on_turn((120, 40));
    let request = send(&mut app, &intents, "and the docs");
    app.apply(accepted(&request));
    assert_eq!(shown(&app, "and the docs"), 1, "{:#?}", screen(&app));

    app.apply(queue(vec![queued(&request, "and the docs")]));
    assert_eq!(shown(&app, "and the docs"), 1, "{:#?}", screen(&app));
    let row = &screen(&app)[usize::from(row_of(&app, "and the docs"))];
    assert!(
        row.contains("· and the docs") && row.contains("next"),
        "{row}"
    );

    app.apply(queue(Vec::new()));
    assert_eq!(shown(&app, "and the docs"), 1, "{:#?}", screen(&app));
    assert_eq!(shown(&app, "· and the docs"), 0, "{:#?}", screen(&app));

    let mut landed = ChatLine {
        request: Some(request.clone()),
        ..crate::testing::line("and the docs", Tone::You)
    };
    landed.item = Some("m1".to_string());
    app.apply(Update::Item {
        session: "s1".to_string(),
        line: landed,
    });
    assert_eq!(shown(&app, "and the docs"), 1, "{:#?}", screen(&app));
}

fn shown_words(app: &App, text: &str) -> bool {
    crate::testing::shows_words(&screen(app), text)
}

/// Each message keeps its own reason after later notices replace the failure notice.
#[test]
fn a_failed_send_waits_in_the_strip() {
    let (mut app, intents) = on_turn((120, 40));
    let first = send(&mut app, &intents, "and the changelog");
    let second = send(&mut app, &intents, "check the docs");
    app.apply(refused(&app, &second));
    app.apply(Update::StartFailed {
        tab: app.tabs[0].id,
        request: Some(first),
        message: "\x1b[31mSession\x1b[0m closed\x00\n\x1b]0;title\x07Open another session"
            .to_string(),
    });
    assert_eq!(
        app.notice.as_deref(),
        Some("Session closed\nOpen another session")
    );
    app.apply(Update::Notice("new notice".to_string()));
    let screen = screen(&app);
    let first = &screen[usize::from(row_of(&app, "✗ and the changelog"))];
    let second = &screen[usize::from(row_of(&app, "✗ check the docs"))];
    assert!(
        first.contains("not sent  Session closed Open another session"),
        "{first}"
    );
    assert!(second.contains("not sent  refused"), "{second}");
    assert!(!shown_words(&app, "/retry"));
}

#[test]
fn a_long_failure_and_message_share_a_narrow_row() {
    let (mut app, intents) = on_turn((40, 16));
    let request = send(&mut app, &intents, "and the changelog");
    app.apply(Update::StartFailed {
        tab: app.tabs[0].id,
        request: Some(request),
        message: "\u{9b}31mSession closed\u{9b}0m".to_string(),
    });
    let row = &screen(&app)[usize::from(row_of(&app, "✗ and the …"))];
    assert!(row.contains("not sent  Session c…"), "{row}");
}

/// A queue that lists a send whose reply failed shows it queued: the runtime holds it.
#[test]
fn a_failed_send_the_queue_lists_is_queued() {
    let (mut app, intents) = on_turn((120, 40));
    let request = send(&mut app, &intents, "and the changelog");
    app.apply(refused(&app, &request));
    app.apply(queue(vec![queued(&request, "and the changelog")]));
    assert_eq!(shown(&app, "and the changelog"), 1, "{:#?}", screen(&app));
    assert!(!shown_words(&app, "not sent"));
    assert!(shown_words(&app, "next"));
}

/// Queued rows follow the running rows in run order, then not-sent ones, and keep their status
/// when the window is narrow.
#[test]
fn message_rows_draw_under_running_rows_at_every_size() {
    for size in [(120, 40), (40, 16)] {
        let (mut app, intents) = on_turn(size);
        app.apply(Update::Running {
            session: "s1".to_string(),
            rows: vec![worker("scout")],
        });
        let failed = send(&mut app, &intents, "and the changelog");
        app.apply(refused(&app, &failed));
        let review = Queued {
            skills: vec!["review".to_string()],
            ..queued("q2", "check the docs")
        };
        let lint = queued("q1", "fix the lint too, then rerun the gate");
        app.apply(queue(vec![lint, review]));

        let preview = match size.0 {
            40 => "✗ and the cha…",
            _ => "✗ and the changelog",
        };
        let rows = [
            row_of(&app, "scout"),
            row_of(&app, "· fix the lint too"),
            row_of(&app, "· /review check"),
            row_of(&app, preview),
        ];
        assert!(
            rows.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "{size:?} {rows:?}"
        );
        let screen = screen(&app);
        let at = |row: u16| &screen[usize::from(row)];
        assert!(at(rows[1]).contains("next"), "{size:?} {}", at(rows[1]));
        assert!(at(rows[2]).contains("queued"), "{size:?} {}", at(rows[2]));
        assert!(
            at(rows[3]).contains("not sent  refused"),
            "{size:?} {}",
            at(rows[3])
        );
        if size.0 == 40 {
            assert!(at(rows[1]).contains('…'), "{}", at(rows[1]));
        }
    }
}

/// Queued rows are Label throughout; a not-sent row marks its failure in Del.
#[test]
fn message_rows_use_label_and_del_only() {
    let (mut app, intents) = on_turn((120, 40));
    let failed = send(&mut app, &intents, "and the changelog");
    app.apply(refused(&app, &failed));
    app.apply(queue(vec![queued("q1", "fix the lint")]));
    let drawn = buffer(&app);
    let label = theme::tone(Tone::Label).fg;
    let del = Some(theme::DEL);
    let (row, column) = find(&screen(&app), "· fix the lint").unwrap();
    assert_eq!(Some(drawn[(column, row)].fg), label);
    assert_eq!(Some(drawn[(column + 2, row)].fg), label);
    let (row, column) = find(&screen(&app), "✗ and the changelog").unwrap();
    assert_eq!(Some(drawn[(column, row)].fg), del);
    assert_eq!(Some(drawn[(column + 2, row)].fg), label);
    let (row, column) = find(&screen(&app), "not sent").unwrap();
    assert_eq!(Some(drawn[(column, row)].fg), del);
}

/// The selection stays on the message it was on while the running rows change around it.
#[test]
fn a_selected_queued_message_stays_selected_through_running_updates() {
    let (mut app, _intents) = on_turn((120, 40));
    app.apply(Update::Running {
        session: "s1".to_string(),
        rows: vec![worker("scout")],
    });
    app.apply(queue(vec![queued("q1", "one"), queued("q2", "two")]));
    press(&mut app, "ctrl-up");
    let key = Some(StripKey::Queued("doc-q2".to_string()));
    assert_eq!(app.tabs[0].selected_row().map(|row| row.key()), key);
    app.apply(Update::Running {
        session: "s1".to_string(),
        rows: vec![worker("scout"), worker("auditor")],
    });
    assert_eq!(app.tabs[0].selected_row().map(|row| row.key()), key);
    app.apply(queue(vec![queued("q1", "one")]));
    assert_eq!(app.tabs[0].selected_row().map(|row| row.key()), None);
}

/// A message its author removed draws nothing: not its line, not that it was not sent.
#[test]
fn a_message_removed_by_its_author_leaves_no_line() {
    let (mut app, intents) = on_turn((120, 40));
    let request = send(&mut app, &intents, "and the docs");
    app.apply(accepted(&request));
    app.apply(queue(vec![queued(&request, "and the docs")]));
    app.apply(Update::Ended {
        session: "s1".to_string(),
        request: request.clone(),
        ending: Ending::Removed,
    });
    app.apply(queue(Vec::new()));
    assert_eq!(shown(&app, "and the docs"), 0, "{:#?}", screen(&app));
    assert!(!shown_words(&app, "not sent"));
    assert!(app.tabs[0].item_line(&own_item(&request)).is_none());
}

/// At the phone floor with a panel, many rows and a not-sent message, the box keeps its row.
#[test]
fn a_panel_never_hides_the_box_with_message_rows() {
    for size in [(40, 16), (45, 21)] {
        let (mut app, intents) = on_turn(size);
        app.apply(Update::Running {
            session: "s1".to_string(),
            rows: vec![worker("scout"), worker("auditor")],
        });
        let failed = send(&mut app, &intents, "the changelog");
        app.apply(refused(&app, &failed));
        let texts = ["one", "two", "three", "four"].map(|text| queued(text, text));
        app.apply(queue(texts.to_vec()));
        app.apply(Update::Prompts {
            session: "s1".to_string(),
            prompts: vec![crate::testing::asking("i1")],
        });
        if app.focus == crate::app::Pane::Panel {
            press(&mut app, "esc");
        }
        assert!(
            find(&screen(&app), "> ").is_some(),
            "{size:?} {:#?}",
            screen(&app)
        );
    }
}

/// Selects the last strip row and opens its menu.
fn open_last_row(app: &mut App) {
    press(app, "ctrl-up enter");
}

fn changed(intents: &std::sync::mpsc::Receiver<Intent>) -> Vec<(String, QueueChange)> {
    let changes = crate::testing::drain(intents).into_iter();
    let changes = changes.filter_map(|intent| match intent {
        Intent::ChangeQueued {
            session,
            request_doc_id,
            change,
            ..
        } if session == "s1" => Some((request_doc_id, change)),
        _ => None,
    });
    changes.collect()
}

/// Enter on a queued row offers edit, steer now and remove; one already steering offers no steer.
#[test]
fn a_queued_row_offers_edit_steer_now_and_remove() {
    let (mut app, _intents) = on_turn((120, 40));
    app.apply(queue(vec![queued("q1", "fix the lint")]));
    open_last_row(&mut app);
    for offered in ["edit", "steer now", "remove"] {
        assert!(shown_words(&app, offered), "{offered}: {:#?}", screen(&app));
    }
    press(&mut app, "esc esc");
    let steering = Queued {
        steering: true,
        ..queued("q1", "fix the lint")
    };
    app.apply(queue(vec![steering]));
    open_last_row(&mut app);
    assert!(shown_words(&app, "edit") && !shown_words(&app, "steer now"));
}

/// Steer now and remove ask the source to change that message.
#[test]
fn steer_now_and_remove_change_the_selected_message() {
    let (mut app, intents) = on_turn((120, 40));
    app.apply(queue(vec![queued("q1", "one"), queued("q2", "two")]));
    open_last_row(&mut app);
    click_text(&mut app, "steer now");
    press(&mut app, "ctrl-up enter");
    click_text(&mut app, "remove");
    let wanted = [
        ("doc-q2".to_string(), QueueChange::SteerNow),
        ("doc-q1".to_string(), QueueChange::Remove),
    ];
    assert_eq!(changed(&intents), wanted);
}

/// Edit puts the message in the box with the draft set aside; enter saves it and the draft comes
/// back.
#[test]
fn an_edited_message_is_saved_by_enter_and_the_draft_comes_back() {
    let (mut app, intents) = on_turn((120, 40));
    app.apply(queue(vec![queued("q1", "and the docs")]));
    type_text(&mut app, "half a thought");
    let draft = app.tabs[0].input.sent();
    open_last_row(&mut app);
    click_text(&mut app, "edit");
    assert_eq!(app.tabs[0].input.sent(), "and the docs");
    assert!(
        shown_words(&app, "editing queued message"),
        "{:#?}",
        screen(&app)
    );
    type_text(&mut app, " too");
    press(&mut app, "enter");
    let rewrite = QueueChange::Rewrite("and the docs too".to_string());
    assert_eq!(changed(&intents), [("doc-q1".to_string(), rewrite)]);
    assert_eq!(app.tabs[0].input.sent(), draft);
    assert!(!shown_words(&app, "editing queued message"));
}

/// The draft set aside keeps what the box held beyond its text: a pasted image comes back with
/// it, whether the edit is dropped or saved.
#[test]
fn the_draft_keeps_its_pasted_image_through_an_edit() {
    let (mut app, _intents) = on_turn((120, 40));
    app.apply(queue(vec![queued("q1", "and the docs")]));
    let image = crate::source::Image {
        name: "shot.png".to_string(),
        media_type: "image/png".to_string(),
        data: "iVBORw0KGgo=".to_string(),
    };
    app.tabs[0].input.attach(image.clone());
    for close in ["esc", "enter"] {
        open_last_row(&mut app);
        click_text(&mut app, "edit");
        assert!(app.tabs[0].input.images().is_empty());
        press(&mut app, close);
        let images = app.tabs[0].input.images();
        assert_eq!(images, std::slice::from_ref(&image), "after {close}");
    }
}

/// Esc drops the edit and brings the draft back; it never stops the running turn.
#[test]
fn esc_drops_an_edit_without_stopping_the_turn() {
    let (mut app, intents) = on_turn((120, 40));
    app.apply(queue(vec![queued("q1", "and the docs")]));
    open_last_row(&mut app);
    click_text(&mut app, "edit");
    assert_eq!(app.tabs[0].input.sent(), "and the docs");
    crate::testing::drain(&intents);
    press(&mut app, "esc");
    assert!(app.tabs[0].input.is_empty());
    let stops = crate::testing::drain(&intents).into_iter();
    assert_eq!(
        stops
            .filter(|intent| matches!(intent, Intent::Interrupt { .. }))
            .count(),
        0
    );
    assert!(!shown_words(&app, "editing queued message"));
}

/// A rewrite that failed comes back to the box with why.
#[test]
fn a_failed_rewrite_comes_back_to_the_box() {
    let (mut app, _intents) = on_turn((120, 40));
    app.apply(Update::QueueChangeFailed {
        tab: app.tabs[0].id,
        change: QueueChange::Rewrite("and the docs too".to_string()),
        message: "This message is no longer pending.".to_string(),
    });
    assert_eq!(app.tabs[0].input.sent(), "and the docs too");
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|notice| notice.contains("no longer pending")));
}

/// Enter on a not-sent row offers retry and discard; retry sends it again under its identity.
#[test]
fn a_not_sent_row_retries_under_its_identity() {
    let (mut app, intents) = on_turn((120, 40));
    let request = send(&mut app, &intents, "and the changelog");
    app.apply(refused(&app, &request));
    open_last_row(&mut app);
    assert!(shown_words(&app, "discard"), "{:#?}", screen(&app));
    click_text(&mut app, "retry");
    assert_eq!(request_of(&sent(&intents)), request);
    assert!(app.tabs[0].unsent.is_empty());
}

/// Discard on a not-sent row drops that message.
#[test]
fn a_not_sent_row_discards_its_message() {
    let (mut app, intents) = on_turn((120, 40));
    let request = send(&mut app, &intents, "and the changelog");
    app.apply(refused(&app, &request));
    open_last_row(&mut app);
    click_text(&mut app, "discard");
    assert!(app.tabs[0].unsent.is_empty());
    assert_eq!(shown(&app, "and the changelog"), 0, "{:#?}", screen(&app));
}

/// `/steer` sends its text into the running turn, and retry sends it the same way.
#[test]
fn steer_sends_into_the_running_turn_and_retry_keeps_it() {
    let (mut app, intents) = on_turn((120, 40));
    type_text(&mut app, "/steer and the docs");
    press(&mut app, "enter");
    let sends = sent(&intents);
    let steered = |sends: &[Intent], text: &str| matches!(sends, [Intent::Send { text: sent, steer: true, .. }] if sent == text);
    assert!(steered(&sends, "and the docs"), "{sends:?}");
    let request = request_of(&sends);
    app.apply(refused(&app, &request));
    open_last_row(&mut app);
    click_text(&mut app, "retry");
    assert!(steered(&sent(&intents), "and the docs"));
}
