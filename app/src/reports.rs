//! Reports that wait for an answer or for a connection. Knows nothing of files or networks, and is told the time.
use crate::counting::{Answer, Day, HOUR, THIRTY_DAYS, day_from, day_of, is_within};
use crate::messages::Message;
use serde::{Deserialize, Serialize};

/// Whoever crashes more often than that before answering has told enough
const MOST_WAITING: usize = 3;
const DAYS_KEPT: Day = 30;
/// Of an app that runs several times at once, one process may go on for long while others come and go
#[cfg(any(windows, test))]
const STARTS_KEPT: usize = 32;

/// What the person chose for reports of crashes
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Reporting {
    #[default]
    Ask,
    Always,
    Never,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reports {
    pub reporting: Reporting,
    /// When the newest crash that the system recorded and we have seen was, in milliseconds since 1970
    pub seen: i64,
    /// For Windows, whose log has the crashes of all programs and all accounts, and doesn't tell the app's version
    #[cfg(any(windows, test))]
    starts: Vec<Start>,
    /// Starts in a row that ended within seconds
    pub short_starts: u8,
    pub waiting: Vec<Waiting>,
    tried_at: Option<i64>,
    stopped_at: Option<i64>,
}

/// A process of this app, whose crash is not known. Never sent
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Start {
    process: String,
    /// As [`crate::Origin`] writes it
    origin: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Waiting {
    /// May be sent, and so doesn't change any more
    pub approved: bool,
    pub message: Message,
}

impl Waiting {
    /// Versions before the first release also kept described problems here that nobody had agreed to send. "Always" is no yes
    /// to these
    fn is_undecided_crash(&self) -> bool {
        !self.approved && self.message.kind != "problem"
    }
}

#[cfg(any(windows, test))]
impl Reports {
    pub fn started(&mut self, process: String, origin: String) {
        self.starts.push(Start { process, origin });
        self.starts.drain(..self.starts.len().saturating_sub(STARTS_KEPT));
    }

    /// What was running in a process that crashed. None if it isn't ours, or this was asked before: then the crash is known.
    pub fn crashed(&mut self, process: &str) -> Option<String> {
        let start = self.starts.iter().position(|start| start.process == process)?;
        Some(self.starts.remove(start).origin)
    }
}

impl Reports {
    /// Something happened. The same crash again only raises a number.
    pub fn add(&mut self, message: Message) {
        if self.reporting == Reporting::Never {
            return;
        }
        let same = self.waiting.iter().position(|known| !known.approved && known.message.is_same_crash(&message));
        let message = match same.map(|same| self.waiting.remove(same).message) {
            Some(same) => Message { times: same.times.saturating_add(message.times), day: message.day, ..same },
            None => message,
        };
        self.waiting.push(Waiting { approved: false, message });
        // The newest is what the person just saw
        self.waiting.drain(..self.waiting.len().saturating_sub(MOST_WAITING));
    }

    /// A problem that the person described, and has said yes to. Goes out at once.
    pub fn add_problem(&mut self, message: Message) {
        self.waiting.push(Waiting { approved: true, message });
        self.tried_at = None;
    }

    /// The newest crash that the person has to decide about.
    pub fn undecided(&self) -> Option<&Message> {
        let asks = self.reporting == Reporting::Ask;
        self.waiting.iter().rev().find(|waiting| asks && waiting.is_undecided_crash()).map(|waiting| &waiting.message)
    }

    /// Goes out at once, also if another one was just tried. False if it doesn't wait for an answer any more.
    pub fn approve(&mut self, id: &str, note: Option<&str>) -> bool {
        let Some(waiting) = self.waiting.iter_mut().find(|waiting| waiting.message.id == id && !waiting.approved) else {
            return false;
        };
        if let Some(note) = note {
            waiting.message.set_note(note);
        }
        waiting.approved = true;
        self.tried_at = None;
        true
    }

    pub fn discard(&mut self, id: &str) {
        self.waiting.retain(|waiting| waiting.message.id != id);
    }

    pub fn choose(&mut self, reporting: Reporting) {
        if self.reporting == Reporting::Always && reporting == Reporting::Ask {
            // These may have arrived already, so they can't be asked about as if they were new
            self.waiting.retain(|waiting| !waiting.approved || waiting.message.kind == "problem");
        }
        self.reporting = reporting;
        if reporting == Reporting::Never {
            // What the person wrote and sent themselves still goes
            self.waiting.retain(|waiting| waiting.message.kind == "problem");
        }
    }

    /// What is to be sent now.
    pub fn due(&mut self, now: i64) -> Vec<Message> {
        self.waiting.retain(|waiting| day_from(&waiting.message.day).is_some_and(|day| day_of(now) - day < DAYS_KEPT));
        if is_within(self.tried_at, HOUR, now) || is_within(self.stopped_at, THIRTY_DAYS, now) {
            return vec![];
        }
        for waiting in &mut self.waiting {
            waiting.approved |= self.reporting == Reporting::Always && waiting.is_undecided_crash();
        }
        let due: Vec<_> = self.waiting.iter().filter(|waiting| waiting.approved).map(|waiting| waiting.message.clone()).collect();
        if !due.is_empty() {
            self.tried_at = Some(now);
        }
        due
    }

    /// Whether the person still wants it, asked right before it goes out.
    pub fn may_send(&self, id: &str) -> bool {
        self.waiting.iter().any(|waiting| waiting.approved && waiting.message.id == id)
    }

    pub fn answered(&mut self, id: &str, now: i64, answer: &Answer) {
        match answer {
            Answer::Done { .. } => self.discard(id),
            Answer::Stop => self.stopped_at = Some(now),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noon on 2026-12-28, the day after the samples
    const NOW: i64 = 20_815 * 24 * HOUR + 12 * HOUR;

    fn crash(id: &str, kind: &str) -> Message {
        let day = "2026-12-27".into();
        Message { id: id.into(), kind: kind.into(), day, times: 1, note: None, details: r#""v":1"#.into() }
    }

    fn ids(messages: Vec<Message>) -> Vec<String> {
        messages.into_iter().map(|message| message.id).collect()
    }

    #[test]
    fn nothing_goes_before_a_yes() {
        let mut reports = Reports::default();
        reports.add(crash("a", "fault"));
        assert!(reports.due(NOW).is_empty());
        assert_eq!(reports.undecided().unwrap().id, "a");
        reports.approve("a", Some(" It fell over. "));
        assert_eq!(reports.undecided(), None);
        let due = reports.due(NOW);
        assert_eq!(due[0].note.as_deref(), Some("It fell over."));
        reports.answered("a", NOW, &Answer::Done { counted: false });
        assert!(reports.waiting.is_empty());
    }

    #[test]
    fn the_same_crash_is_one_report_until_it_is_approved() {
        let mut reports = Reports::default();
        for id in ["a", "b"] {
            reports.add(crash(id, "fault"));
        }
        assert_eq!((reports.waiting.len(), reports.waiting[0].message.times), (1, 2));
        reports.approve("a", None);
        reports.add(crash("c", "fault"));
        assert_eq!((reports.waiting.len(), reports.waiting[0].message.times), (2, 2));
    }

    #[test]
    fn always_and_never() {
        let mut reports = Reports::default();
        reports.choose(Reporting::Always);
        reports.add(crash("a", "fault"));
        assert_eq!(reports.undecided(), None);
        assert_eq!(ids(reports.due(NOW)), ["a"]);
        reports.add(crash("b", "fault"));
        assert_eq!(reports.waiting.len(), 2, "the first one was tried, and doesn't change any more");
        assert!(reports.due(NOW + HOUR - 1).is_empty());
        assert_eq!(ids(reports.due(NOW + HOUR)), ["a", "b"]);
        reports.add(crash("c", "fault"));
        reports.choose(Reporting::Ask);
        assert!(!reports.may_send("a"));
        assert!(reports.due(NOW + 2 * HOUR).is_empty());
        assert_eq!(
            (reports.waiting.len(), reports.undecided().unwrap().id.as_str()),
            (1, "c"),
            "not tried yet, so it can be asked about"
        );
        reports.choose(Reporting::Never);
        reports.add(crash("d", "fault"));
        assert!(reports.waiting.is_empty());
    }

    #[test]
    fn only_the_newest_three_and_for_thirty_days() {
        let mut reports = Reports::default();
        for (id, kind) in [("a", "fault"), ("b", "abort"), ("c", "hang"), ("d", "panic")] {
            reports.add(crash(id, kind));
            reports.approve(id, None);
        }
        assert_eq!(ids(reports.due(NOW + 28 * 24 * HOUR)), ["b", "c", "d"]);
        assert!(reports.due(NOW + 29 * 24 * HOUR).is_empty());
        assert!(reports.waiting.is_empty());
    }

    #[test]
    fn a_problem_without_a_yes_is_never_sent() {
        let waiting = vec![Waiting { approved: false, message: crash("a", "problem") }];
        let mut reports = Reports { waiting, ..Default::default() };
        assert_eq!(reports.undecided(), None);
        reports.choose(Reporting::Always);
        assert!(reports.due(NOW).is_empty());
    }

    #[test]
    fn only_the_first_answer_counts() {
        let mut reports = Reports::default();
        reports.add(crash("a", "fault"));
        reports.add(crash("b", "abort"));
        assert_eq!((reports.approve("a", None), reports.approve("a", Some("Too late"))), (true, false));
        reports.discard("b");
        assert!(!reports.approve("b", None));
        assert_eq!(reports.due(NOW)[0].note, None);
    }

    #[test]
    fn a_crash_counts_once_and_only_in_our_own_processes() {
        let mut reports = Reports::default();
        for i in 0..=STARTS_KEPT {
            reports.started(format!("{i}-a"), format!("version {i}"));
        }
        assert_eq!(reports.crashed("0-a"), None, "too long ago");
        assert_eq!(reports.crashed("1-b"), None, "the same number, but another process");
        assert_eq!(reports.crashed("1-a").as_deref(), Some("version 1"));
        assert_eq!(reports.crashed("1-a"), None);
    }

    #[test]
    fn a_stop_holds_until_the_report_is_too_old() {
        let mut reports = Reports::default();
        reports.add(crash("a", "fault"));
        reports.approve("a", None);
        reports.answered("a", NOW, &Answer::Stop);
        assert!(reports.due(NOW + 2 * HOUR).is_empty());
        assert_eq!(reports.waiting.len(), 1);
    }
}
