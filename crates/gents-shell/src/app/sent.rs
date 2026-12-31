use std::time::{Duration, Instant};

use super::strip::Unsent;
use super::transcript::{blank, own_item, ChatLine};
use super::App;
use crate::sample::Tone;
use crate::source::{Ending, Image, Intent, Queued};

/// The client deadline of one send (Lean `ClientOptimisticSend.timeout`), the desktop's
/// `CHAT_SEND_DEADLINE_MS`.
pub(crate) const SEND_DEADLINE: Duration = Duration::from_secs(30);

/// What starts the row an own line adds once its message was not sent, before the keys or how
/// its request ended.
pub(super) const NOT_SENT_ROW: &str = "not sent   ";

const NOTHING_UNSENT: &str = "no unsent message in this session";

/// Lean `ClientOptimisticSend.Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Pending,
    Confirmed,
    Failed,
    Discarded,
}

/// Lean `ClientOptimisticSend.ViewToken`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shown {
    Sending,
    Delivered,
    Failed,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct View {
    pub(crate) shown: Shown,
    pub(crate) retry: bool,
    pub(crate) discard: bool,
}

/// Lean `ClientOptimisticSend.view` of a chat send: every send carries its own request id.
/// observes no refusal of this client, so every failure keeps Retry.
pub(crate) fn view(status: Status) -> View {
    let (shown, retry, discard) = match status {
        Status::Pending => (Shown::Sending, false, false),
        Status::Confirmed => (Shown::Delivered, false, false),
        Status::Failed => (Shown::Failed, true, true),
        Status::Discarded => (Shown::Hidden, false, false),
    };
    View {
        shown,
        retry,
        discard,
    }
}

/// Lean `ClientOptimisticSend.Drawn`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Drawn {
    View(Shown),
    Ended(Ending),
}

/// Lean `ClientOptimisticSend.ownLine`: what the shell's own line for a message shows, until
/// the session's row for it is `published`, or once its request `ended` unclaimed. A message the
/// queue lists, or that failed, shows in the strip instead.
pub(crate) fn own_line(
    status: Status,
    published: bool,
    ended: Option<Ending>,
    listed: bool,
) -> Option<Drawn> {
    match (published, status, ended) {
        (true, ..) | (_, Status::Discarded, _) => None,
        (_, _, Some(Ending::Replaced | Ending::Removed)) => None,
        (false, _, Some(ending)) => Some(Drawn::Ended(ending)),
        (false, Status::Failed, None) => None,
        (false, _, None) if listed => None,
        (false, status, None) => Some(Drawn::View(view(status).shown)),
    }
}

/// Lean `ClientOptimisticSend.inStrip`: the message is a strip row, its own line kept undrawn.
pub(crate) fn in_strip(
    status: Status,
    published: bool,
    ended: Option<Ending>,
    listed: bool,
) -> bool {
    !published && ended.is_none() && (listed || status == Status::Failed)
}

/// Lean `ClientOptimisticSend.working`: a tab shows its agent working while it follows a turn
/// or a message it sent is pending.
pub(crate) fn working(turn: bool, statuses: impl IntoIterator<Item = Status>) -> bool {
    turn || statuses.into_iter().any(|status| status == Status::Pending)
}

/// Lean `ClientOptimisticSend.followsTurn`: a turn is the tab's own when it answers a send of the
/// tab, or starts a message whose reply was `Accepted`.
pub(crate) fn follows_turn(answered: bool, accepted: bool) -> bool {
    answered || accepted
}

/// One message this shell sent (Lean `ClientOptimisticSend.Message`), kept while it may still
/// fail: its tab, the agent and text Retry sends again, and the identity it sends them under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sent {
    pub(crate) request: String,
    pub(crate) tab: u64,
    pub(crate) agent: String,
    pub(crate) text: String,
    pub(crate) images: Vec<Image>,
    /// Sent into the running turn, as Retry sends it again.
    pub(crate) steer: bool,
    pub(crate) status: Status,
    reason: String,
    /// When a pending send with no reply fails.
    until: Instant,
}

impl Sent {
    /// Lean `compose`.
    pub(crate) fn compose(
        request: String,
        tab: u64,
        agent: String,
        text: String,
        images: Vec<Image>,
        steer: bool,
        now: Instant,
    ) -> Sent {
        Sent {
            request,
            tab,
            agent,
            text,
            images,
            steer,
            status: Status::Pending,
            reason: String::new(),
            until: now + SEND_DEADLINE,
        }
    }

    /// Lean `Message.payload`: the shell still holds what Retry would send.
    pub(crate) fn payload(&self) -> bool {
        matches!(self.status, Status::Pending | Status::Failed)
    }

    /// Lean `receive`.
    pub(crate) fn reply(&mut self, failure: Option<&str>) {
        self.status = match (failure, self.status) {
            (None, Status::Discarded) => Status::Discarded,
            (None, _) => Status::Confirmed,
            (Some(reason), Status::Pending | Status::Failed) => {
                if !reason.trim().is_empty() {
                    self.reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
                }
                Status::Failed
            }
            (Some(_), status) => status,
        };
    }

    /// Lean `timeout`, once `now` is past the deadline.
    pub(crate) fn tick(&mut self, now: Instant) {
        if self.status == Status::Pending && now >= self.until {
            self.status = Status::Failed;
            self.reason = format!("No reply within {}s", SEND_DEADLINE.as_secs());
        }
    }

    /// Lean `retry`: the same payload again under the same identity.
    pub(crate) fn retry(&mut self, now: Instant) {
        if self.status == Status::Failed {
            self.status = Status::Pending;
            self.reason.clear();
            self.until = now + SEND_DEADLINE;
        }
    }

    /// Lean `discard`.
    pub(crate) fn discard(&mut self) {
        if self.status == Status::Failed {
            self.status = Status::Discarded;
        }
    }
}

/// This shell's own line for the message it sends as `request`.
fn own(request: &str, text: String) -> ChatLine {
    ChatLine {
        text,
        tone: Tone::You,
        item: Some(own_item(request)),
        change: None,
        under: None,
        tool: None,
        request: None,
    }
}

impl App {
    /// Lean `compose`: picks the message's identity and draws its own line last in tab `at`,
    /// before the message leaves.
    pub(super) fn compose(
        &mut self,
        at: usize,
        text: String,
        images: Vec<Image>,
        steer: bool,
    ) -> Intent {
        let request = uuid::Uuid::new_v4().to_string();
        let tab = &mut self.tabs[at];
        tab.lines.extend([own(&request, text.clone()), blank()]);
        let agent = tab.agent_id.clone();
        let sent = Sent::compose(
            request.clone(),
            tab.id,
            agent.clone(),
            text.clone(),
            images.clone(),
            steer,
            Instant::now(),
        );
        self.sent.push(sent);
        self.unanswered.push(request.clone());
        Intent::Send {
            tab: tab.id,
            session: tab.session.clone(),
            agent,
            text,
            request,
            images,
            steer,
        }
    }

    /// Whether a message waits on its reply, so the deadline needs a clock.
    pub(crate) fn waiting(&self) -> bool {
        self.sent.iter().any(|sent| sent.status == Status::Pending)
    }

    /// Lean `timeout` of each pending message past its deadline. Its tab stops working unless
    /// it still has a reason to (Lean `working`).
    pub(super) fn send_deadlines(&mut self, now: Instant) {
        let mut failed = Vec::new();
        for sent in &mut self.sent {
            let pending = sent.status == Status::Pending;
            sent.tick(now);
            if pending && sent.status == Status::Failed {
                failed.push(sent.tab);
            }
        }
        failed.into_iter().for_each(|tab| self.stop_working(tab));
        self.settle();
    }

    /// Lean `working`: tab `id` stops working unless its own turn runs or a send is pending.
    pub(super) fn stop_working(&mut self, id: u64) {
        let statuses = self.sent.iter().filter(|sent| sent.tab == id);
        let statuses = statuses.map(|sent| sent.status);
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
            let own = tab.turn.is_some() && tab.turn == tab.own_turn;
            tab.following &= working(own, statuses);
        }
    }

    /// The runtime ended `request` before claiming it: its send is released and its own line
    /// shows how it ended, as Lean `ownLine` says, with nothing to act on, and is an own line
    /// no more (Lean `endOwn`).
    pub(super) fn ended(&mut self, session: &str, request: &str, ending: Ending) {
        self.started_accepted(request);
        let at = self.sent.iter().position(|sent| sent.request == request);
        let sent = at.map(|at| self.sent.remove(at));
        let status = sent.as_ref().map_or(Status::Confirmed, |sent| sent.status);
        let Some(tab) = self.showing(session) else {
            return;
        };
        let id = tab.id;
        let Some(at) = tab.item_line(&own_item(request)) else {
            return;
        };
        match own_line(status, false, Some(ending), false) {
            Some(Drawn::Ended(ending)) => {
                let shown = &mut tab.lines[at];
                let text = sent.map_or_else(|| shown.text.clone(), |sent| sent.text);
                shown.text = format!("{text}\n{NOT_SENT_ROW}{}", ending.name());
                shown.item = None;
            }
            _ => {
                tab.lines.drain(at..(at + 2).min(tab.lines.len()));
            }
        }
        self.stop_working(id);
    }

    /// The active tab's newest message whose own line offers `offered`.
    fn unsent(&self, offered: fn(View) -> bool) -> Option<usize> {
        let tab = self.tabs[self.active].id;
        let unsent = |sent: &Sent| sent.tab == tab && offered(view(sent.status));
        self.sent.iter().rposition(unsent)
    }

    /// Lean `retry`: the active tab's newest unsent message again, under its identity.
    pub(super) fn retry_send(&mut self) {
        match self.unsent(|view| view.retry) {
            Some(at) => self.retry_at(at),
            None => self.notice = Some(NOTHING_UNSENT.to_string()),
        }
    }

    /// Lean `retry` of the message sent as `request`, from its not-sent row.
    pub(super) fn retry_request(&mut self, request: &str) {
        let offered = |sent: &Sent| sent.request == request && view(sent.status).retry;
        if let Some(at) = self.sent.iter().position(offered) {
            self.retry_at(at);
        }
    }

    /// Lean `retry` of the `at`th message. A tab still starting only waits again: its first send
    /// is still the source's to take.
    fn retry_at(&mut self, at: usize) {
        if self.says_lost() {
            return;
        }
        let tab = &mut self.tabs[self.active];
        let now = Instant::now();
        let sent = &mut self.sent[at];
        sent.retry(now);
        tab.following = true;
        tab.since = Some(now);
        if tab.starting {
            self.notice = Some(super::STARTING.to_string());
            self.settle();
            return;
        }
        tab.starting = tab.session.is_none();
        self.unanswered.push(sent.request.clone());
        let intent = Intent::Send {
            tab: tab.id,
            session: tab.session.clone(),
            agent: sent.agent.clone(),
            text: sent.text.clone(),
            request: sent.request.clone(),
            images: sent.images.clone(),
            steer: sent.steer,
        };
        self.settle();
        self.emit(intent);
    }

    /// Lean `discard`: the active tab's newest unsent message.
    pub(super) fn discard_send(&mut self) {
        match self.unsent(|view| view.discard) {
            Some(at) => {
                self.sent[at].discard();
                self.settle();
            }
            None => self.notice = Some(NOTHING_UNSENT.to_string()),
        }
    }

    /// Lean `discard` of the message sent as `request`, from its not-sent row.
    pub(super) fn discard_request(&mut self, request: &str) {
        let offered = |sent: &Sent| sent.request == request && view(sent.status).discard;
        if let Some(at) = self.sent.iter().position(offered) {
            self.sent[at].discard();
            self.settle();
        }
    }

    /// Whether `request` was answered `Accepted`, which its turn or its end now settles.
    pub(super) fn started_accepted(&mut self, request: &str) -> bool {
        let at = self
            .accepted
            .iter()
            .position(|accepted| accepted == request);
        at.map(|at| self.accepted.swap_remove(at)).is_some()
    }

    /// Lean `receive`, and whether the reply answers a send of this shell.
    pub(super) fn replied(&mut self, request: &str, failure: Option<&str>) -> bool {
        let answered = self.unanswered.iter().position(|sent| sent == request);
        let answered = answered.map(|at| self.unanswered.swap_remove(at)).is_some();
        let sent = self.sent.iter_mut().find(|sent| sent.request == request);
        if let Some(sent) = sent {
            sent.reply(failure);
            self.settle();
        }
        answered
    }

    /// The queue the runtime holds in `session`: the failed sends it lists are confirmed (Lean
    /// `observe`), since the runtime has them, and the selected row stays on its message.
    pub(super) fn queued(&mut self, session: &str, entries: Vec<Queued>) {
        let Some(tab) = self.showing(session) else {
            return;
        };
        let key = tab.selected_row().map(|row| row.key());
        let id = tab.id;
        let listed: Vec<_> = entries
            .iter()
            .map(|entry| entry.request_id.clone())
            .collect();
        tab.queued = entries;
        tab.reselect(key);
        for sent in &mut self.sent {
            if sent.tab == id && sent.status == Status::Failed && listed.contains(&sent.request) {
                sent.status = Status::Confirmed;
            }
        }
        self.settle();
    }

    /// Keeps each sent message's own line as Lean `ownLine` and `inStrip` say, and forgets the
    /// messages that can no longer fail or whose own line is gone: Lean `observe`, since the
    /// session's row of a message takes the place of its own line (`Tab::put`, `Tab::reopen`).
    /// Each tab's failed messages the queue does not list are its not-sent rows.
    pub(super) fn settle(&mut self) {
        let tabs = &mut self.tabs;
        self.sent.retain(|sent| {
            let Some(tab) = tabs.iter_mut().find(|tab| tab.id == sent.tab) else {
                return false;
            };
            let Some(at) = tab.item_line(&own_item(&sent.request)) else {
                return false;
            };
            let listed = tab.lists(&sent.request);
            let kept = own_line(sent.status, false, None, listed).is_some()
                || in_strip(sent.status, false, None, listed);
            if !kept {
                tab.lines.drain(at..(at + 2).min(tab.lines.len()));
            }
            sent.payload()
        });
        for tab in &mut self.tabs {
            let key = tab.selected_row().map(|row| row.key());
            let failed = self.sent.iter().filter(|sent| {
                sent.tab == tab.id && sent.status == Status::Failed && !tab.lists(&sent.request)
            });
            tab.unsent = failed
                .map(|sent| Unsent {
                    request: sent.request.clone(),
                    text: sent.text.clone(),
                    reason: sent.reason.clone(),
                })
                .collect();
            tab.reselect(key);
        }
    }
}

#[cfg(test)]
mod conformance {
    use serde_json::Value;

    use super::*;
    use crate::app::transcript::{blank, own_item, ChatLine, Tab};
    use crate::sample::Tone;
    use crate::source::Update;

    fn cases() -> Value {
        let output = gents_lean_contract::run_prepared_generator(
            &gents_lean_contract::proofs_dir().unwrap(),
            "Proofs.Conformance.ClientOptimisticSend:olean",
            "Proofs/Conformance/ClientOptimisticSend.lean",
        )
        .unwrap();
        serde_json::from_str(&output).unwrap()
    }

    fn status(token: &str) -> Status {
        match token {
            "pending" => Status::Pending,
            "confirmed" => Status::Confirmed,
            "failed" => Status::Failed,
            "discarded" => Status::Discarded,
            other => panic!("unmodeled status {other}"),
        }
    }

    fn token(status: Status) -> &'static str {
        match status {
            Status::Pending => "pending",
            Status::Confirmed => "confirmed",
            Status::Failed => "failed",
            Status::Discarded => "discarded",
        }
    }

    fn shown(shown: Shown) -> &'static str {
        match shown {
            Shown::Sending => "sending",
            Shown::Delivered => "delivered",
            Shown::Failed => "failed",
            Shown::Hidden => "hidden",
        }
    }

    /// A model line as the tab holds it: an own line under its item, a told line under `m` and
    /// its item, with its request when it is the session's row of a message.
    fn line(case: &Value) -> ChatLine {
        let (item, request) = match case["kind"].as_str().unwrap() {
            "own" => (own_item(&case["id"].to_string()), None),
            _ => {
                let request = case["request"].as_u64().map(|id| id.to_string());
                (format!("m{}", case["item"]), request)
            }
        };
        ChatLine {
            text: case["text"].to_string(),
            tone: Tone::You,
            item: Some(item),
            change: None,
            under: None,
            tool: None,
            request,
        }
    }

    fn lines(case: &Value) -> Vec<ChatLine> {
        let lines = case.as_array().unwrap().iter().map(line);
        lines.flat_map(|line| [line, blank()]).collect()
    }

    fn tab(lines: Vec<ChatLine>) -> Tab {
        Tab {
            lines,
            ..Tab::new_session()
        }
    }

    /// Lean `observe` as the shell takes it: the session's row of `held` lands on its own line
    /// in a real tab, and `settle` forgets the message.
    fn observe(held: Sent) {
        let (mut app, _intents) = crate::testing::connected(crate::keys::KeySet::Vim, 80, 24);
        app.tabs[0].session = Some("s1".to_string());
        app.compose(0, held.text, held.images, false);
        app.sent[0].status = held.status;
        let request = Some(app.sent[0].request.clone());
        let line = ChatLine {
            request,
            ..line(&serde_json::json!({ "kind": "told", "item": 1, "text": 0 }))
        };
        app.apply(Update::Item {
            session: "s1".to_string(),
            line: line.clone(),
        });
        assert_eq!(app.tabs[0].lines, [line, blank()]);
        assert!(app.sent.is_empty(), "{:?}", app.sent);
    }

    /// The model's runtime and transport around one `Sent`: each create waits on the wire until
    /// the trace commits, refuses or drops it, and each reply until it is received or lost. The
    /// clock moves only at the trace's deadlines. After `observe` the shell holds no send, which
    /// Lean shows as confirmed with no payload: no later reply reaches it.
    fn replay(trace: &Value) {
        let mut now = Instant::now();
        let (mut sent, mut wire, mut replies) = (None::<Sent>, 0, Vec::new());
        let actions = trace["actions"].as_array().unwrap();
        for (index, action) in actions.iter().enumerate() {
            let ok = action["ok"].as_bool();
            let mut take = || {
                let at = replies.iter().position(|reply| Some(*reply) == ok).unwrap();
                replies.remove(at)
            };
            match action["kind"].as_str().unwrap() {
                "compose" => {
                    let compose = Sent::compose(
                        String::new(),
                        0,
                        String::new(),
                        String::new(),
                        Vec::new(),
                        false,
                        now,
                    );
                    sent = Some(compose);
                    wire += 1;
                }
                "commit" => {
                    wire -= 1;
                    replies.push(true);
                }
                "refuse" | "drop" => {
                    wire -= 1;
                    replies.push(false);
                }
                "loseReply" => {
                    take();
                }
                "receive" => {
                    let reply = take();
                    if let Some(sent) = sent.as_mut() {
                        sent.reply((!reply).then_some("refused"));
                    }
                }
                "timeout" => {
                    now += SEND_DEADLINE;
                    sent.as_mut().unwrap().tick(now);
                }
                "retry" => {
                    sent.as_mut().unwrap().retry(now);
                    wire += 1;
                }
                "discard" => sent.as_mut().unwrap().discard(),
                "observe" => observe(sent.take().unwrap()),
                other => panic!("unmodeled action {other}"),
            }
            let status = sent.as_ref().map_or(Status::Confirmed, |sent| sent.status);
            let after = &trace["after"][index];
            let shown = serde_json::json!({
                "status": token(status),
                "payload": sent.as_ref().is_some_and(Sent::payload),
                "wire": wire,
                "retryOffered": view(status).retry,
            });
            let expected = serde_json::json!({
                "status": after["status"],
                "payload": after["payload"],
                "wire": after["wire"],
                "retryOffered": after["retryOffered"],
            });
            assert_eq!(shown, expected, "{}", Value::from(&actions[..=index]));
        }
    }

    #[test]
    fn the_shell_decides_its_sends_as_the_lean_optimistic_send_owner() {
        let cases = cases();
        let views = cases["views"].as_array().unwrap();
        let chat = |case: &&Value| case["refused"] == false;
        let chat: Vec<_> = views.iter().filter(chat).collect();
        assert_eq!(chat.len(), 4);
        for case in chat {
            let shown_view = view(status(case["status"].as_str().unwrap()));
            assert_eq!(shown(shown_view.shown), case["view"], "{case}");
            assert_eq!(shown_view.retry, case["retry"], "{case}");
            assert_eq!(shown_view.discard, case["discard"], "{case}");
        }

        let own_lines = cases["ownLines"].as_array().unwrap();
        assert_eq!(own_lines.len(), 96);
        for case in own_lines {
            let status = status(case["status"].as_str().unwrap());
            let endings = [
                Ending::Interrupted,
                Ending::Failed,
                Ending::Expired,
                Ending::Replaced,
                Ending::Removed,
            ];
            let ended = case["ended"].as_str().map(|token| {
                let mut endings = endings.into_iter();
                endings.find(|shown| shown.name() == token).unwrap()
            });
            let (published, listed) = (case["published"] == true, case["listed"] == true);
            let drawn = own_line(status, published, ended, listed);
            let drawn = drawn.map(|drawn| match drawn {
                Drawn::View(token) => serde_json::json!({ "view": shown(token) }),
                Drawn::Ended(ended) => serde_json::json!({ "ended": ended.name() }),
            });
            assert_eq!(drawn.unwrap_or_default(), case["line"], "{case}");
            let strip = in_strip(status, published, ended, listed);
            assert_eq!(Some(strip), case["strip"].as_bool(), "{case}");
        }

        let workings = cases["workings"].as_array().unwrap();
        assert_eq!(workings.len(), 14);
        for case in workings {
            let statuses = case["statuses"].as_array().unwrap().iter();
            let statuses = statuses.map(|token| status(token.as_str().unwrap()));
            let turn = case["turn"].as_bool().unwrap();
            assert_eq!(
                Some(working(turn, statuses)),
                case["working"].as_bool(),
                "{case}"
            );
        }

        let replies = cases["replies"].as_array().unwrap();
        assert_eq!(replies.len(), 6);
        for case in replies {
            let request = case["id"].to_string();
            let followed = case["followed"].as_u64().map(|turn| turn.to_string());
            let queued = case["queued"].as_bool().unwrap();
            let reply = Update::reply("s1".to_string(), request, followed.as_deref(), queued);
            let token = match reply {
                Update::Turn { .. } => "turn",
                Update::Accepted { .. } => "accepted",
                other => panic!("not a reply: {other:?}"),
            };
            assert_eq!(token, case["reply"], "{case}");
        }

        let follows = cases["follows"].as_array().unwrap();
        assert_eq!(follows.len(), 4);
        for case in follows {
            let answered = case["answered"].as_bool().unwrap();
            let accepted = case["accepted"].as_bool().unwrap();
            let follows = follows_turn(answered, accepted);
            assert_eq!(Some(follows), case["follows"].as_bool(), "{case}");
        }

        let traces = cases["traces"].as_array().unwrap();
        assert!(traces.len() > 100);
        for trace in traces {
            replay(trace);
        }

        let lands = cases["lands"].as_array().unwrap();
        assert!(lands.len() > 100);
        for case in lands {
            let mut shown = tab(lines(&case["lines"]));
            let landed = lines(&serde_json::json!([case["line"]])).remove(0);
            shown.put(landed);
            assert_eq!(shown.lines, lines(&case["after"]), "{case}");
        }

        let reopens = cases["reopens"].as_array().unwrap();
        assert!(reopens.len() > 100);
        for case in reopens {
            let mut shown = tab(lines(&case["lines"]));
            shown.reopen(lines(&case["rows"]));
            assert_eq!(shown.lines, lines(&case["after"]), "{case}");
        }
    }
}
