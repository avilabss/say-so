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
    /// Until when the system's records of crashes are read, in milliseconds since 1970. At first when the app was started for the
    /// first time, as what the system knows of earlier isn't from this installation, or was answered in it
    pub seen: i64,
    /// This start and those before, the newest last
    starts: Vec<Start>,
    /// Starts in a row that ended within seconds, for whatever reason
    pub short_starts: u8,
    /// Reading the system's records has begun and not ended, so the app ended in the middle of it
    pub is_reading: bool,
    /// By when it happened, the newest last
    pub waiting: Vec<Waiting>,
    tried_at: Option<i64>,
    /// Tries in a row that the app ended in
    cut_off: u8,
    stopped_at: Option<i64>,
}

/// One start of the app until it ended. Never sent
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Start {
    /// Goes with the notes and records of its crash
    pub id: String,
    /// For Windows, whose log has the crashes of all programs and all accounts, and only names the process
    #[cfg(windows)]
    pub process: String,
    /// As [`crate::Origin`] writes it. That log doesn't tell the app's version either
    #[cfg(windows)]
    pub origin: String,
    /// In milliseconds since 1970, as an app can start, crash and start again within one second
    pub at: i64,
    /// What the person had chosen when it ended. It decides about its crash whenever that becomes known, whatever the clock said and
    /// whatever was chosen since
    pub choice: Reporting,
    /// The least that was chosen while it ran, for a hang that it survived: nobody knows which choice that was under
    pub least: Reporting,
    /// Not if it only ended: people look at something and close the app, and systems end it when they need the memory
    pub crashed_at: Option<i64>,
    /// When our signal handler says so, until one of MetricKit's records was found to be of that crash
    #[cfg(any(target_vendor = "apple", test))]
    pub marked_at: Option<i64>,
}

impl Reporting {
    fn least(self, other: Reporting) -> Reporting {
        match (self, other) {
            (Reporting::Never, _) | (_, Reporting::Never) => Reporting::Never,
            (Reporting::Always, Reporting::Always) => Reporting::Always,
            _ => Reporting::Ask,
        }
    }
}

impl Start {
    fn has_failed(&self) -> bool {
        self.crashed_at.is_some_and(|at| (0..=SHORT_START).contains(&(at - self.at)))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Waiting {
    /// May be sent, and so doesn't change any more
    pub approved: bool,
    /// "Always" was chosen when it happened. It is a yes to what happens from then on, so not to what was already waiting
    #[serde(default)]
    is_agreed: bool,
    /// When it happened, in milliseconds since 1970. Never sent, as the message has the day
    #[serde(default)]
    at: i64,
    pub message: Message,
}

impl Waiting {
    /// Versions before the first release also kept described problems here that nobody had agreed to send. "Always" is no yes
    /// to these
    fn is_undecided_crash(&self) -> bool {
        !self.approved && self.message.kind != "problem"
    }
}

impl Reports {
    /// The app starts. Tells how many starts right before this one were short.
    pub fn begin(&mut self, start: Start) -> u8 {
        if self.seen > start.at {
            // The clock was put back, perhaps before the last crash. Its start tells whether that is known. If it is as late again by
            // now, this can't be seen, and that crash is lost
            self.seen = start.at - i64::from(DAYS_KEPT) * 24 * HOUR * 1000;
        }
        self.starts.push(Start { choice: self.reporting, least: self.reporting, ..start });
        self.starts.drain(..self.starts.len().saturating_sub(STARTS_KEPT));
        self.short_starts = self.short_starts.saturating_add(1);
        self.short_starts - 1
    }

    /// The start that crashed then, in milliseconds since 1970. None if there is none such, or its crash is known.
    pub fn crashed(&mut self, which: &dyn Fn(&Start) -> bool, at: i64) -> Option<&Start> {
        let start = self.starts.iter_mut().rev().find(|start| which(start)).filter(|start| start.crashed_at.is_none())?;
        start.crashed_at = Some(at);
        Some(start)
    }

    /// What was running in a process of ours, as [`crate::Origin`] writes it
    #[cfg(windows)]
    pub fn origin_of(&self, process: &str) -> Option<String> {
        self.starts.iter().rev().find(|start| start.process == process).map(|start| start.origin.clone())
    }

    /// Our signal handler said so, before this start began.
    #[cfg(any(target_vendor = "apple", test))]
    pub fn marked(&mut self, at: i64) {
        if let Some(start) = self.starts.iter_mut().rev().find(|start| start.at <= at) {
            (start.crashed_at, start.marked_at) = (Some(at), Some(at));
        }
    }

    /// A note of a crash, with what the person had chosen then. None if the crash is known.
    #[cfg(any(target_os = "android", target_os = "linux", windows, test))]
    pub fn noted(&mut self, id: &str, at: i64) -> Option<Reporting> {
        if !self.starts.iter().any(|start| start.id == id) {
            // From a version before the first release, or it couldn't be written down. The note is certainly ours, as it was in our
            // folder. Now its start is known, should the file stay. It is the first to go when there are too many
            self.starts.insert(0, Start { id: id.into(), ..Default::default() });
        }
        self.crashed(&|start| start.id == id, at).map(|start| start.choice)
    }

    /// What the person had chosen when the app crashed or hung in this second, for MetricKit, which doesn't say in which start.
    /// `this` is the start that hears of it, so not that one. None if it is from before this installation.
    ///
    /// Only our mark is certain, and only for one record, if it `is_alone` in telling of a crash around then. By the time it could also be
    /// another start's, if the clock was put back in between. Then a "Never" in any of them counts, and an "Always" isn't enough to send
    /// it without a question.
    ///
    /// iOS 16 only tells the minute, with 0 seconds, and a newer system does so by chance. Several starts can have crashed in a minute, so
    /// then it is always a question, and only our mark says that a start crashed.
    #[cfg(any(target_vendor = "apple", test))]
    pub fn recorded(&mut self, second: i64, is_hang: bool, is_alone: bool, this: &str) -> Option<Reporting> {
        let is_minute = second % 60 == 0;
        // The record is made after the mark, so its second can be the next one
        let is_then = |at: Option<i64>| at.is_some_and(|at| (second - 1..=second).contains(&(at / 1000)));
        let mut others: Vec<_> = self.starts.iter_mut().rev().filter(|start| start.id != this).collect();
        if !is_hang && let Some(i) = others.iter().position(|start| is_then(start.marked_at)) {
            others[i].marked_at = None;
            if is_alone && !is_minute {
                return Some(others[i].choice);
            }
        }
        let least = others.iter().map(|start| start.least).fold(Reporting::Ask, Reporting::least);
        // Told again, or with others. Another start may only have been a quick look
        let is_known = others.iter().any(|start| is_then(start.crashed_at));
        let latest = (second + if is_minute { 59 } else { 0 }) * 1000 + 999; // A start is before its crash
        match others.iter_mut().find(|start| start.at <= latest) {
            // Where there was no stack left to mark it on
            Some(start) if !is_hang && !is_known && !is_minute => start.crashed_at = Some(latest),
            None if latest < self.seen => return None,
            _ => {}
        }
        Some(least)
    }

    /// Whether the two starts before this one crashed, and there may be something to do about it.
    pub fn keeps_failing(&self) -> bool {
        self.reporting != Reporting::Never && self.last_two().iter().filter(|start| start.has_failed()).count() == 2
    }

    /// Whether at least one of them is known to have crashed.
    pub fn has_failed(&self) -> bool {
        self.last_two().iter().any(Start::has_failed)
    }

    fn last_two(&self) -> &[Start] {
        let before = &self.starts[..self.starts.len().saturating_sub(1)];
        &before[before.len().saturating_sub(2)..]
    }

    /// Something happened, in milliseconds since 1970, when the person had chosen this. The same crash again only raises a number.
    pub fn add(&mut self, message: Message, at: i64, choice: Reporting) {
        if self.reporting == Reporting::Never || choice == Reporting::Never {
            return;
        }
        let is_agreed = self.reporting == Reporting::Always && choice == Reporting::Always;
        let mut new = Waiting { approved: false, is_agreed, at, message };
        let same = self
            .waiting
            .iter()
            .position(|known| !known.approved && known.is_agreed == is_agreed && known.message.is_same_crash(&new.message));
        if let Some(known) = same.map(|same| self.waiting.remove(same)) {
            let times = known.message.times.saturating_add(new.message.times);
            let newer = if known.at > at { known.message.day.clone() } else { new.message.day };
            new = Waiting { at: known.at.max(at), message: Message { times, day: newer, ..known.message }, ..new };
        }
        // The newest is what the person just saw
        let place = self.waiting.iter().position(|known| known.at > new.at).unwrap_or(self.waiting.len());
        self.waiting.insert(place, new);
        self.waiting.drain(..self.waiting.len().saturating_sub(MOST_WAITING));
    }

    /// A problem that the person described, and has said yes to. Goes out at once.
    pub fn add_problem(&mut self, message: Message, at: i64) {
        self.waiting.push(Waiting { approved: true, is_agreed: false, at, message });
        self.tried_at = None;
    }

    /// Whether a crash waits that nobody has tried to send yet, with or without a question.
    #[cfg(target_vendor = "apple")]
    pub fn has_news(&self) -> bool {
        self.waiting.iter().any(Waiting::is_undecided_crash)
    }

    /// The newest crash that the person has to decide about.
    pub fn undecided(&self) -> Option<&Message> {
        let mut waiting = self.waiting.iter().rev();
        waiting.find(|waiting| waiting.is_undecided_crash() && !waiting.is_agreed).map(|waiting| &waiting.message)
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

    /// `this` is the start in which the person chooses.
    pub fn choose(&mut self, reporting: Reporting, this: &str) {
        if self.reporting == reporting {
            return;
        }
        for start in &mut self.starts {
            // The others have ended, or nobody knows. So a yes isn't for them, but a no is
            start.choice = match (reporting, start.choice) {
                _ if start.id == this => reporting,
                (Reporting::Always, before) | (Reporting::Ask, before @ Reporting::Never) => before,
                _ => reporting,
            };
            start.least = start.least.least(start.choice);
        }
        self.waiting.iter_mut().for_each(|waiting| waiting.is_agreed = false);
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
        for waiting in &mut self.waiting {
            waiting.approved |= waiting.is_undecided_crash() && waiting.is_agreed;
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
    /// Not a full minute, which is all that iOS 16 tells
    const AT: i64 = NOW + 1;

    fn crash(id: &str, kind: &str) -> Message {
        let day = "2026-12-27".into();
        Message { id: id.into(), kind: kind.into(), day, times: 1, note: None, details: r#""v":1"#.into() }
    }

    fn start(id: &str, at: i64) -> Start {
        Start { id: id.into(), at, ..Default::default() }
    }

    fn ids(messages: Vec<Message>) -> Vec<String> {
        messages.into_iter().map(|message| message.id).collect()
    }

    #[test]
    fn nothing_goes_before_a_yes() {
        let mut reports = Reports::default();
        reports.add(crash("a", "fault"), NOW, Reporting::Ask);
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
            reports.add(crash(id, "fault"), NOW, Reporting::Ask);
        }
        assert_eq!((reports.waiting.len(), reports.waiting[0].message.times), (1, 2));
        reports.approve("a", None);
        reports.add(crash("c", "fault"), NOW, Reporting::Ask);
        assert_eq!((reports.waiting.len(), reports.waiting[0].message.times), (2, 2));
    }

    #[test]
    fn always_and_never() {
        let mut reports = Reports::default();
        reports.choose(Reporting::Always, "");
        reports.add(crash("a", "fault"), NOW, Reporting::Always);
        assert_eq!(reports.undecided(), None);
        assert_eq!(ids(reports.due(NOW)), ["a"]);
        reports.tried();
        reports.add(crash("b", "fault"), NOW, Reporting::Always);
        assert_eq!(reports.waiting.len(), 2, "the first one was tried, and doesn't change any more");
        assert!(reports.due(NOW + HOUR - 1).is_empty());
        assert_eq!(ids(reports.due(NOW + HOUR)), ["a", "b"]);
        reports.add(crash("c", "fault"), NOW, Reporting::Always);
        reports.choose(Reporting::Ask, "");
        assert!(!reports.may_send("a"));
        assert!(reports.due(NOW + 2 * HOUR).is_empty());
        let undecided = reports.undecided().unwrap().id.clone();
        assert_eq!((reports.waiting.len(), undecided.as_str()), (1, "c"), "not tried yet, so it can be asked about");
        reports.choose(Reporting::Always, "");
        assert!(reports.due(NOW + 2 * HOUR).is_empty(), "from before this choice");
        reports.choose(Reporting::Never, "");
        reports.add(crash("d", "fault"), NOW, Reporting::Always);
        assert!(reports.waiting.is_empty());
    }

    #[test]
    fn what_was_chosen_when_it_crashed_decides_also_if_that_is_known_late() {
        use Reporting::*;
        let mut reports = Reports::default();
        for (id, choice) in [("ask", Ask), ("never", Never), ("ask again", Ask), ("always", Always), ("and on", Always)] {
            reports.begin(start(id, 0));
            reports.choose(choice, id);
        }
        let choices = |reports: &mut Reports| {
            let mut reports = reports.clone();
            ["ask", "never", "ask again", "always", "and on", "unknown"].map(|id| reports.noted(id, 1).unwrap())
        };
        // "Never" also takes back what was there before
        assert_eq!(choices(&mut reports), [Never, Never, Ask, Always, Always, Ask]);
        reports.choose(Ask, "and on");
        reports.choose(Always, "and on");
        assert_eq!(choices(&mut reports), [Never, Never, Ask, Ask, Always, Ask], "the second yes is a new one");

        for (choice, waits, goes) in [(Never, 0, 0), (Ask, 1, 0), (Always, 1, 1)] {
            let mut reports = Reports { reporting: Always, ..Default::default() };
            reports.add(crash("a", "fault"), NOW, choice);
            assert_eq!((reports.waiting.len(), reports.due(NOW).len()), (waits, goes));
        }
        // The same crash, but only one is agreed to
        reports.add(crash("a", "fault"), NOW, Ask);
        reports.add(crash("b", "fault"), NOW, Always);
        assert_eq!(ids(reports.due(NOW)), ["b"]);
        assert_eq!(reports.undecided().unwrap().id, "a");
    }

    #[test]
    fn a_crash_is_known_once() {
        let mut reports = Reports::default();
        for i in 0..=STARTS_KEPT {
            reports.begin(start(&i.to_string(), 0));
        }
        assert_eq!(reports.crashed(&|start| start.id == "0", 1), None, "too long ago");
        assert!(reports.crashed(&|start| start.id == "1", 1).is_some());
        assert_eq!(reports.noted("1", 1), None);
        assert_eq!(reports.noted("from before", 1), Some(Reporting::Ask));
        assert_eq!(reports.noted("from before", 1), None, "the note couldn't be removed");
    }

    #[test]
    fn only_two_starts_that_crashed_at_once_are_a_failing_app() {
        let keeps_failing = |crashes: [Option<i64>; 2]| {
            let mut reports = Reports::default();
            for (id, at) in [("a", 1000), ("b", 61_000), ("c", 62_000)] {
                reports.begin(start(id, at));
            }
            for (id, at) in ["a", "b"].iter().zip(crashes) {
                at.map(|at| reports.crashed(&|start| start.id == *id, at));
            }
            assert_eq!(reports.has_failed(), crashes != [None, None] && crashes != [Some(11_001), None]);
            reports.keeps_failing()
        };
        assert!(keeps_failing([Some(11_000), Some(61_900)]));
        assert!(!keeps_failing([None, None]), "two quick looks");
        assert!(!keeps_failing([None, Some(61_900)]));
        assert!(!keeps_failing([Some(11_001), Some(61_900)]), "the first one ran for a while");
        assert!(!keeps_failing([Some(11_001), None]));
    }

    #[test]
    fn metrickit_tells_of_the_start_before() {
        let second = AT * 1000;
        let started = |starts: &[i64]| {
            let mut reports = Reports { seen: second - 5000, ..Default::default() };
            starts.iter().zip(["a", "b", "c"]).for_each(|(at, id)| {
                reports.begin(start(id, second + at));
            });
            reports
        };
        let failed = |reports: &Reports| reports.starts.iter().map(Start::has_failed).collect::<Vec<_>>();
        // The first one left its mark, and the second was a quick look within the same second
        let mut reports = started(&[-1000, 700, 1200]);
        reports.marked(second + 200);
        reports.recorded(AT, false, true, "c");
        assert_eq!(failed(&reports), [true, false, false]);
        // Told together with another crash, and once more
        let mut reports = started(&[-1000, 700, 1200]);
        reports.marked(second + 200);
        reports.recorded(AT, false, false, "c");
        reports.recorded(AT, false, false, "c");
        assert_eq!(failed(&reports), [true, false, false]);
        // Without a mark, and told at once in the next start
        let mut reports = started(&[200, 700]);
        reports.recorded(AT, false, true, "b");
        assert_eq!(failed(&reports), [true, false]);
        // A hang isn't the end
        let mut reports = started(&[200, 700]);
        assert_eq!(reports.recorded(AT, true, true, "b"), Some(Reporting::Ask));
        assert_eq!(failed(&reports), [false, false]);
        assert_eq!(reports.recorded(AT - 60, false, true, "b"), None, "from before this installation");
    }

    #[test]
    fn metrickit_alone_is_no_proof_of_a_yes() {
        use Reporting::*;
        let mut reports = Reports { reporting: Always, ..Default::default() };
        reports.begin(start("a", AT * 1000));
        reports.begin(start("b", AT * 1000 + 5000));
        assert_eq!(reports.recorded(AT, false, true, "b"), Some(Ask));
        assert_eq!(reports.recorded(AT - 9999, false, true, "b"), Some(Ask), "perhaps of an earlier installation");
        let mut marked = Reports { reporting: Always, ..Default::default() };
        marked.begin(start("a", AT * 1000));
        marked.marked(AT * 1000 + 900);
        marked.begin(start("b", AT * 1000 + 5000));
        let several = marked.clone();
        assert_eq!(marked.recorded(AT + 1, true, true, "b"), Some(Ask), "it may have hung before the person chose");
        assert_eq!(marked.recorded(AT + 1, false, true, "b"), Some(Always));
        assert_eq!(marked.recorded(AT + 1, false, true, "b"), Some(Ask), "a start crashes only once");
        let mut marked = several;
        assert_eq!(marked.recorded(AT + 1, false, false, "b"), Some(Ask), "nobody knows which of them it is");
        assert_eq!(marked.recorded(AT + 1, false, false, "b"), Some(Ask));

        // The first one crashes under "Never", without a mark. Then the clock is put back, but the starts are still in order
        let mut reports = Reports { reporting: Never, ..Default::default() };
        reports.begin(start("a", 900_000));
        reports.begin(start("b", 1_000_000));
        reports.choose(Always, "b");
        reports.begin(start("c", 1_030_000));
        assert_eq!(reports.recorded(1061, false, true, "c"), Some(Never));
        reports.begin(start("d", 1_070_000));
        assert_eq!(reports.recorded(1061, false, true, "d"), Some(Never), "told twice");
    }

    #[test]
    fn a_time_without_seconds_is_the_whole_minute_and_always_a_question() {
        use Reporting::*;
        for (before, asked) in [(Always, Ask), (Ask, Ask), (Never, Never)] {
            // The first start of this installation, 20 seconds into the minute that the record names
            let mut reports = Reports { seen: NOW * 1000 + 20_000, reporting: before, ..Default::default() };
            reports.begin(start("a", NOW * 1000 + 20_000));
            reports.reporting = Always;
            reports.begin(start("b", NOW * 1000 + 40_000));
            let mut marked = reports.clone();
            assert_eq!(reports.recorded(NOW, false, true, "b"), Some(asked), "not dropped");
            assert_eq!(reports.starts[0].crashed_at, None, "it may have been another");
            assert_eq!(reports.recorded(NOW - 60, false, true, "b"), None, "from before this installation");
            (marked.starts[0].crashed_at, marked.starts[0].marked_at) = (Some(NOW * 1000 + 33_000), Some(NOW * 1000 + 33_000));
            assert_eq!(marked.recorded(NOW, false, true, "b"), Some(asked));
        }

        // Also with a mark in that very second, as on iOS 16 the record can still be of another crash
        let mut reports = Reports { reporting: Always, ..Default::default() };
        reports.begin(start("a", NOW * 1000 - 5000));
        reports.marked(NOW * 1000 + 100);
        reports.begin(start("b", NOW * 1000 + 5000));
        assert_eq!(reports.recorded(NOW, false, true, "b"), Some(Ask));

        // A newer system tells the second, also of a crash in a minute's first one. Another crash in that minute keeps its own mark
        for order in [[NOW, NOW + 30], [NOW + 30, NOW]] {
            let mut reports = Reports { reporting: Never, ..Default::default() };
            reports.begin(start("a", NOW * 1000 - 5000));
            reports.marked(NOW * 1000 + 100);
            reports.reporting = Always;
            reports.begin(start("b", NOW * 1000 + 20_000));
            reports.marked(NOW * 1000 + 30_100);
            reports.begin(start("c", NOW * 1000 + 35_000));
            for at in order {
                let choice = if at == NOW { Never } else { Always };
                assert_eq!(reports.recorded(at, false, true, "c"), Some(choice));
            }
        }
    }

    #[test]
    fn a_try_that_was_cut_off_doesnt_count_but_not_for_ever() {
        let mut reports = Reports::default();
        reports.add(crash("a", "fault"), NOW, Reporting::Ask);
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
            reports.add(crash(id, kind), NOW, Reporting::Ask);
            reports.approve(id, None);
        }
        assert_eq!(ids(reports.due(NOW + 28 * 24 * HOUR)), ["b", "c", "d"]);
        assert!(reports.due(NOW + 29 * 24 * HOUR).is_empty());
        assert!(reports.waiting.is_empty());
    }

    #[test]
    fn a_problem_without_a_yes_is_never_sent() {
        let waiting = vec![Waiting { approved: false, is_agreed: true, at: NOW, message: crash("a", "problem") }];
        let mut reports = Reports { waiting, ..Default::default() };
        assert_eq!(reports.undecided(), None);
        reports.choose(Reporting::Always, "");
        assert!(reports.due(NOW).is_empty());
    }

    #[test]
    fn only_the_first_answer_counts() {
        let mut reports = Reports::default();
        reports.add(crash("a", "fault"), NOW, Reporting::Ask);
        reports.add(crash("b", "abort"), NOW, Reporting::Ask);
        assert_eq!((reports.approve("a", None), reports.approve("a", Some("Too late"))), (true, false));
        reports.discard("b");
        assert!(!reports.approve("b", None));
        assert_eq!(reports.due(NOW)[0].note, None);
    }

    #[test]
    fn a_stop_holds_until_the_report_is_too_old() {
        let mut reports = Reports::default();
        reports.add(crash("a", "fault"), NOW, Reporting::Ask);
        reports.approve("a", None);
        reports.answered("a", NOW, &Answer::Stop);
        assert!(reports.due(NOW + 2 * HOUR).is_empty());
        assert_eq!(reports.waiting.len(), 1);
    }
}
