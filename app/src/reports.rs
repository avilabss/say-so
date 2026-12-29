//! Reports that wait for an answer or for a connection. Knows nothing of files or networks, and is told the time.
use crate::counting::{Answer, Day, HOUR, THIRTY_DAYS, day_from, day_of, is_within};
use crate::messages::Message;
use serde::{Deserialize, Serialize};

/// Whoever crashes more often than that before answering has told enough
const MOST_WAITING: usize = 3;
const DAYS_KEPT: Day = 30;
/// In milliseconds. An app that crashes sooner after its start probably does so at every start
pub const SHORT_START: i64 = 10_000;
/// So often a report goes out again at the next start, if the app ended while it was sent. After that once an hour, in case it is
/// the sending that ends the app
const MOST_CUT_OFF: u8 = 3;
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
    /// In seconds since 1970
    chosen_at: i64,
    /// When the last "Never" ended, in seconds since 1970. What crashed until then is never asked about, also if it only becomes
    /// known later
    never_until: Option<i64>,
    /// When the newest crash that the system recorded and we have seen was, in milliseconds since 1970. At first when the app was
    /// started for the first time, as what the system knows of earlier isn't from this installation, or was answered in it
    pub seen: i64,
    /// For Windows, whose log has the crashes of all programs and all accounts, and doesn't tell the app's version
    #[cfg(any(windows, test))]
    starts: Vec<Start>,
    /// Starts in a row that ended within seconds, for whatever reason
    pub short_starts: u8,
    /// This start and the two before, the newest last
    recent: Vec<Recent>,
    /// In the order in which they became known. Those that become known together are sorted by their time
    pub waiting: Vec<Waiting>,
    tried_at: Option<i64>,
    /// Tries in a row that the app ended in
    cut_off: u8,
    stopped_at: Option<i64>,
}

/// Whether a start failed. Never sent
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Recent {
    /// In milliseconds since 1970, as an app can start, crash and start again within one second
    at: i64,
    /// When it is known to have crashed, if within seconds. Not if it only ended: people look at something and close the app, and
    /// systems end it when they need the memory
    failed_at: Option<i64>,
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
    /// When it happened, in seconds since 1970. Never sent, as the message has the day
    #[serde(default)]
    at: i64,
    pub message: Message,
}

impl Waiting {
    /// "Always" is a yes to what happens from then on, so not to what was already waiting.
    fn is_agreed(&self, always_since: Option<i64>) -> bool {
        always_since.is_some_and(|since| self.at > since)
    }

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
    /// The app starts. Tells how many starts right before this one were short.
    pub fn begin(&mut self, now: i64) -> u8 {
        self.recent.push(Recent { at: now, failed_at: None });
        self.recent.drain(..self.recent.len().saturating_sub(3));
        self.short_starts = self.short_starts.saturating_add(1);
        self.short_starts - 1
    }

    /// The app crashed then, in milliseconds since 1970. May be told more than once.
    pub fn failed(&mut self, at: i64) {
        let start = self.recent.iter_mut().rev().find(|start| start.at <= at);
        if let Some(start) = start.filter(|start| at - start.at <= SHORT_START) {
            start.failed_at.get_or_insert(at);
        }
    }

    /// The app crashed in this second or up to one before, but not in the newest start. That is the one which hears of it.
    #[cfg(any(target_vendor = "apple", test))]
    pub fn failed_about(&mut self, second: i64) {
        // An app can start again within the second in which it crashed, and one crash isn't two failed starts
        let is_known = |start: &Recent| start.failed_at.is_some_and(|at| (second - 1..=second).contains(&(at / 1000)));
        let newest = self.recent.pop();
        if !self.recent.iter().any(is_known) {
            self.failed(second * 1000 + 999); // A start is before its crash
        }
        self.recent.extend(newest);
    }

    /// Whether the two starts before this one crashed, and there may be something to do about it.
    pub fn keeps_failing(&self) -> bool {
        self.reporting != Reporting::Never
            && matches!(self.recent[..], [Recent { failed_at: Some(_), .. }, Recent { failed_at: Some(_), .. }, _])
    }

    /// Whether at least one of them is known to have crashed.
    pub fn has_failed(&self) -> bool {
        self.recent.iter().any(|start| start.failed_at.is_some())
    }

    fn always_since(&self) -> Option<i64> {
        (self.reporting == Reporting::Always).then_some(self.chosen_at)
    }

    /// Something happened, in seconds since 1970. The same crash again only raises a number.
    pub fn add(&mut self, message: Message, at: i64, now: i64) {
        // From a time that is still to come, the clock was put back since. Then nobody knows what the person had chosen, and is asked
        let at = if at > now { 0 } else { at };
        if self.reporting == Reporting::Never || self.never_until.is_some_and(|until| at <= until) {
            return;
        }
        let since = self.always_since();
        let mut new = Waiting { approved: false, at, message };
        let same = self.waiting.iter().position(|known| {
            !known.approved && known.is_agreed(since) == new.is_agreed(since) && known.message.is_same_crash(&new.message)
        });
        if let Some(same) = same.map(|same| self.waiting.remove(same).message) {
            let Message { day, times, .. } = new.message;
            new.message = Message { times: same.times.saturating_add(times), day, ..same };
        }
        self.waiting.push(new);
        // The newest is what the person just saw
        self.waiting.drain(..self.waiting.len().saturating_sub(MOST_WAITING));
    }

    /// A problem that the person described, and has said yes to. Goes out at once.
    pub fn add_problem(&mut self, message: Message, at: i64) {
        self.waiting.push(Waiting { approved: true, at, message });
        self.tried_at = None;
    }

    /// Whether a crash waits that nobody has tried to send yet, with or without a question.
    #[cfg(target_vendor = "apple")]
    pub fn has_news(&self) -> bool {
        self.waiting.iter().any(Waiting::is_undecided_crash)
    }

    /// The newest crash that the person has to decide about.
    pub fn undecided(&self) -> Option<&Message> {
        let since = self.always_since();
        let mut waiting = self.waiting.iter().rev();
        waiting.find(|waiting| waiting.is_undecided_crash() && !waiting.is_agreed(since)).map(|waiting| &waiting.message)
    }

    /// What is too old to be sent. To be called before anything is shown or approved, so that no yes is for nothing.
    pub fn forget_old(&mut self, now: i64) {
        self.waiting.retain(|waiting| day_from(&waiting.message.day).is_some_and(|day| day_of(now) - day < DAYS_KEPT));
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

    pub fn choose(&mut self, reporting: Reporting, now: i64) {
        if self.reporting != reporting {
            // What waits is from before, also if the clock was put back since
            self.chosen_at = self.waiting.iter().map(|waiting| waiting.at).fold(now, i64::max);
        }
        if self.reporting == Reporting::Never && reporting != Reporting::Never {
            self.never_until = Some(now);
        }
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
        self.forget_old(now);
        let is_cut_off = (1..=MOST_CUT_OFF).contains(&self.cut_off);
        if is_within(self.tried_at, HOUR, now) && !is_cut_off || is_within(self.stopped_at, THIRTY_DAYS, now) {
            return vec![];
        }
        let since = self.always_since();
        for waiting in &mut self.waiting {
            waiting.approved |= waiting.is_undecided_crash() && waiting.is_agreed(since);
        }
        let due: Vec<_> = self.waiting.iter().filter(|waiting| waiting.approved).map(|waiting| waiting.message.clone()).collect();
        if !due.is_empty() {
            self.tried_at = Some(now);
            self.cut_off = self.cut_off.saturating_add(1);
        }
        due
    }

    /// The app is still there after sending, whatever came of it.
    pub fn tried(&mut self) {
        self.cut_off = 0;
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
        reports.add(crash("a", "fault"), NOW, NOW);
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
            reports.add(crash(id, "fault"), NOW, NOW);
        }
        assert_eq!((reports.waiting.len(), reports.waiting[0].message.times), (1, 2));
        reports.approve("a", None);
        reports.add(crash("c", "fault"), NOW, NOW);
        assert_eq!((reports.waiting.len(), reports.waiting[0].message.times), (2, 2));
    }

    #[test]
    fn always_and_never() {
        let mut reports = Reports::default();
        reports.choose(Reporting::Always, NOW - 1);
        reports.add(crash("a", "fault"), NOW, NOW);
        assert_eq!(reports.undecided(), None);
        assert_eq!(ids(reports.due(NOW)), ["a"]);
        reports.tried();
        reports.add(crash("b", "fault"), NOW, NOW);
        assert_eq!(reports.waiting.len(), 2, "the first one was tried, and doesn't change any more");
        assert!(reports.due(NOW + HOUR - 1).is_empty());
        assert_eq!(ids(reports.due(NOW + HOUR)), ["a", "b"]);
        reports.add(crash("c", "fault"), NOW, NOW);
        reports.choose(Reporting::Ask, NOW);
        assert!(!reports.may_send("a"));
        assert!(reports.due(NOW + 2 * HOUR).is_empty());
        assert_eq!(
            (reports.waiting.len(), reports.undecided().unwrap().id.as_str()),
            (1, "c"),
            "not tried yet, so it can be asked about"
        );
        reports.choose(Reporting::Never, NOW);
        reports.add(crash("d", "fault"), NOW, NOW);
        assert!(reports.waiting.is_empty());
    }

    #[test]
    fn always_is_a_yes_to_what_happens_from_then_on() {
        let mut reports = Reports::default();
        reports.add(crash("a", "fault"), NOW, NOW);
        reports.choose(Reporting::Always, NOW - HOUR); // The clock was put back in between
        assert!(reports.due(NOW).is_empty());
        reports.add(crash("b", "fault"), NOW + 1, NOW + 1);
        assert_eq!(ids(reports.due(NOW + 1)), ["b"], "the same crash, but only one is agreed to");
        assert_eq!(reports.undecided().unwrap().id, "a");
        assert!(reports.approve("a", None));
        assert_eq!(ids(reports.due(NOW + 1)), ["a", "b"]);

        // Chosen a second time: what was not sent under the first is from before
        reports.add(crash("c", "abort"), NOW + 2, NOW + 2);
        reports.choose(Reporting::Ask, NOW + 3);
        reports.choose(Reporting::Always, NOW + 4);
        assert!(reports.due(NOW + 2 * HOUR).is_empty());
        assert_eq!(reports.undecided().unwrap().id, "c");
    }

    #[test]
    fn only_two_starts_that_crashed_at_once_are_a_failing_app() {
        let keeps_failing = |crashes: &[i64]| {
            let mut reports = Reports::default();
            let now = NOW * 1000;
            for start in [now - 60_300, now - 300, now] {
                reports.begin(start);
            }
            crashes.iter().for_each(|ago| reports.failed(now - ago));
            reports.keeps_failing()
        };
        assert!(keeps_failing(&[60_300, 100]));
        assert!(!keeps_failing(&[]), "two quick looks");
        assert!(!keeps_failing(&[100, 100]), "one crash, told twice");
        assert!(!keeps_failing(&[50_299, 100]), "the first one ran for a while");
        assert!(!keeps_failing(&[60_301, 100]), "the first one is from before");
    }

    #[test]
    fn one_crash_is_one_failed_start_however_often_it_is_told() {
        let second = NOW * 1000;
        let mut reports = Reports::default();
        reports.begin(second - 1000);
        reports.failed(second + 200); // Its mark
        reports.begin(second + 700);
        reports.begin(second + 1200);
        reports.failed_about(NOW);
        assert!(!reports.keeps_failing(), "the second start was a quick look");

        // Without a mark, and told at once in the next start
        let mut reports = Reports::default();
        reports.begin(second + 200);
        reports.begin(second + 700);
        reports.failed_about(NOW);
        assert_eq!(reports.recent.iter().map(|start| start.failed_at.is_some()).collect::<Vec<_>>(), [true, false]);
        reports.begin(second + 5000);
        reports.failed_about(NOW + 4);
        assert!(reports.keeps_failing(), "another crash is another failed start");
    }

    #[test]
    fn what_crashed_under_never_stays_unknown() {
        let mut reports = Reports::default();
        reports.choose(Reporting::Never, NOW);
        reports.choose(Reporting::Ask, NOW + 10);
        reports.add(crash("a", "fault"), NOW + 10, NOW + 20);
        reports.add(crash("b", "fault"), NOW + 99, NOW + 20);
        assert_eq!(reports.undecided(), None);
        reports.add(crash("c", "fault"), NOW + 11, NOW + 20);
        assert_eq!(reports.undecided().unwrap().id, "c");
    }

    #[test]
    fn a_try_that_was_cut_off_doesnt_count_but_not_for_ever() {
        let mut reports = Reports::default();
        reports.add(crash("a", "fault"), NOW, NOW);
        reports.approve("a", None);
        let tries = (0..10).filter(|_| !reports.due(NOW).is_empty()).count();
        assert_eq!(tries, 1 + usize::from(MOST_CUT_OFF));
        assert_eq!(ids(reports.due(NOW + HOUR)), ["a"]);
        reports.tried();
        assert!(reports.due(NOW + HOUR).is_empty());
    }

    #[test]
    fn only_the_newest_three_and_for_thirty_days() {
        let mut reports = Reports::default();
        for (id, kind) in [("a", "fault"), ("b", "abort"), ("c", "hang"), ("d", "panic")] {
            reports.add(crash(id, kind), NOW, NOW);
            reports.approve(id, None);
        }
        assert_eq!(ids(reports.due(NOW + 28 * 24 * HOUR)), ["b", "c", "d"]);
        assert!(reports.due(NOW + 29 * 24 * HOUR).is_empty());
        assert!(reports.waiting.is_empty());
    }

    #[test]
    fn a_problem_without_a_yes_is_never_sent() {
        let waiting = vec![Waiting { approved: false, at: NOW, message: crash("a", "problem") }];
        let mut reports = Reports { waiting, ..Default::default() };
        assert_eq!(reports.undecided(), None);
        reports.choose(Reporting::Always, NOW - 1);
        assert!(reports.due(NOW).is_empty());
    }

    #[test]
    fn only_the_first_answer_counts() {
        let mut reports = Reports::default();
        reports.add(crash("a", "fault"), NOW, NOW);
        reports.add(crash("b", "abort"), NOW, NOW);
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
        reports.add(crash("a", "fault"), NOW, NOW);
        reports.approve("a", None);
        reports.answered("a", NOW, &Answer::Stop);
        assert!(reports.due(NOW + 2 * HOUR).is_empty());
        assert_eq!(reports.waiting.len(), 1);
    }
}
