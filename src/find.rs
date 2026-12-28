//! ⌘K (Ctrl+Shift+K): the sessions of every machine the window sees, the open ones and those in the agents'
//! histories listed so far, found by any words of their title, first prompt, folder, machine or agent. ⌘J
//! (Ctrl+Shift+J): the next session waiting for an answer, whichever machine it is on. The overlay that shows them
//! is `ChatView::find_dialog`.

use crate::acp::PastSession;
use crate::hub::Hub;
use crate::proto::{SessionInfo, Status};

/// What a hit opens.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// an open session, by sid
    Open(String),
    /// one of an agent's past sessions: its `Hub::past` key and the session
    Past(String, PastSession),
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub found: Found,
    pub title: String,
    /// machine · agent · folder, and for a past one when it was last used
    pub sub: String,
    /// an open one's state
    pub status: Option<Status>,
}

/// Most hits shown: the list is for picking, not browsing.
pub const MOST: usize = 60;

/// Every word of `query` is somewhere in `hay` (case ignored); an empty query matches all.
pub fn matches(hay: &str, query: &str) -> bool {
    let hay = hay.to_lowercase();
    query.to_lowercase().split_whitespace().all(|w| hay.contains(w))
}

/// The open sessions (the latest used first), then the past ones not open (the latest first).
pub fn hits(h: &Hub, query: &str) -> Vec<Hit> {
    let mut out = vec![];
    for i in open(&h.sessions, |machine| h.unreachable(machine).is_some()) {
        let title = title_of(i);
        // the place names the machine
        let sub = format!("{} · {}", i.label(), h.place(&i.machine, &i.cwd));
        if matches(&format!("{title}\n{}\n{sub}\n{}\n{}", i.first_prompt, i.cwd, i.agent_id), query) {
            out.push(Hit { found: Found::Open(i.sid.clone()), title, sub, status: Some(i.status) });
        }
    }
    let mut past: Vec<(u64, Hit)> = vec![];
    for (key, p) in &h.past {
        let kind = crate::agents::Kind::of(&p.kind);
        let opened: Vec<&str> = h.sessions.iter().filter(|i| !i.acp.is_empty() && i.machine == p.machine).map(|i| i.acp.as_str()).collect();
        for s in p.list.iter().flatten().filter(|s| !opened.iter().any(|acp| kind.same_session(&s.id, acp))) {
            let title = if s.title.trim().is_empty() || s.title == s.id { "Untitled".to_string() } else { s.title.clone() };
            let sub = format!("{} · {}", p.label, h.place(&p.machine, &s.cwd));
            if matches(&format!("{title}\n{sub}\n{}", s.cwd), query) {
                let when = crate::ui::iso_ms(&s.updated).unwrap_or(0);
                let sub = match crate::ui::ago(&s.updated, crate::proto::now_ms()) {
                    Some(ago) => format!("{sub} · {ago}"),
                    None => sub,
                };
                past.push((when, Hit { found: Found::Past(key.clone(), s.clone()), title, sub, status: None }));
            }
        }
    }
    past.sort_by_key(|(when, _)| std::cmp::Reverse(*when));
    out.extend(past.into_iter().map(|(_, hit)| hit));
    out.truncate(MOST);
    out
}

/// The open sessions, the latest used first. Those of a machine that can't be reached read closed meanwhile
/// (`machines::down`): they stay, offline, as in the tree.
fn open(sessions: &[SessionInfo], offline: impl Fn(&str) -> bool) -> Vec<&SessionInfo> {
    let mut open: Vec<&SessionInfo> = sessions.iter().filter(|i| i.status != Status::Closed || offline(&i.machine)).collect();
    open.sort_by_key(|i| std::cmp::Reverse(i.last.max(i.created)));
    open
}

/// A session's name in the tree: its title, else its first prompt's first line.
pub fn title_of(i: &SessionInfo) -> String {
    match (i.title.is_empty(), i.first_prompt.is_empty()) {
        (false, _) => i.title.clone(),
        (true, false) => i.first_prompt.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string(),
        (true, true) => "New session".to_string(),
    }
}

/// The session ⌘J goes to: of those waiting for an answer, the one after `selected` in the order they were last
/// used (the longest waiting first), round again past the last; None when none waits but the selected one.
pub fn next_waiting(sessions: &[SessionInfo], selected: Option<&str>) -> Option<String> {
    let mut waiting: Vec<&SessionInfo> = sessions.iter().filter(|i| i.status == Status::Waiting).collect();
    waiting.sort_by_key(|i| (i.last, i.created));
    let at = selected.and_then(|sid| waiting.iter().position(|i| i.sid == sid));
    let next = match at {
        Some(n) => waiting.get(n + 1).or(waiting.first()),
        None => waiting.first(),
    }?;
    (Some(next.sid.as_str()) != selected).then(|| next.sid.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(sid: &str, status: Status, last: u64) -> SessionInfo {
        SessionInfo { sid: sid.into(), status, last, ..Default::default() }
    }

    #[test]
    fn words_anywhere() {
        let hay = "Fix the login bug\nhp · Hermes · ~/Projects/app";
        assert!(matches(hay, ""));
        assert!(matches(hay, "login HP"));
        assert!(matches(hay, "proj bug"));
        assert!(!matches(hay, "login desktop"));
        assert!(matches("Sửa lỗi đăng nhập", "đăng"));
    }

    #[test]
    fn a_machine_out_of_reach_keeps_its_sessions() {
        let on = |sid: &str, machine: &str, status, last| SessionInfo { machine: machine.into(), ..s(sid, status, last) };
        let list = vec![on("closed", "", Status::Closed, 40), on("here", "", Status::Ready, 10), on("hp/1", "hp", Status::Closed, 20)];
        let sids = |offline: &str| open(&list, |m| m == offline).iter().map(|i| i.sid.clone()).collect::<Vec<_>>();
        assert_eq!(sids("hp"), ["hp/1", "here"]);
        assert_eq!(sids("none"), ["here"]);
    }

    #[test]
    fn waiting_in_turn() {
        let list = vec![s("a", Status::Waiting, 30), s("b", Status::Running, 10), s("c", Status::Waiting, 20), s("d", Status::Waiting, 40)];
        // longest waiting first: c (20), a (30), d (40), then round
        assert_eq!(next_waiting(&list, None).as_deref(), Some("c"));
        assert_eq!(next_waiting(&list, Some("b")).as_deref(), Some("c"));
        assert_eq!(next_waiting(&list, Some("c")).as_deref(), Some("a"));
        assert_eq!(next_waiting(&list, Some("a")).as_deref(), Some("d"));
        assert_eq!(next_waiting(&list, Some("d")).as_deref(), Some("c"));
        // only the one shown waits: nowhere to go
        let one = vec![s("a", Status::Waiting, 30), s("b", Status::Ready, 10)];
        assert_eq!(next_waiting(&one, Some("a")), None);
        assert_eq!(next_waiting(&one, Some("b")).as_deref(), Some("a"));
        assert_eq!(next_waiting(&[s("b", Status::Ready, 1)], None), None);
    }
}
