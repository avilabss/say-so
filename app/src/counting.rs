//! When to count, and what to say. Knows nothing of files or networks, and is told the time.
use crate::messages::{Count, json};
use serde::{Deserialize, Serialize};
use time::{Date, Duration, Month, OffsetDateTime};

const EPOCH: Date = OffsetDateTime::UNIX_EPOCH.date();

pub const HOUR: i64 = 60 * 60;
pub const THIRTY_DAYS: i64 = 30 * 24 * HOUR;

/// Days since 1970, in UTC
pub type Day = i32;

/// The numbers are seconds since 1970, by the device's clock.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Counting {
    /// None until the person was asked
    pub allowed: Option<bool>,
    pub started_before: bool,
    /// The day on which the server last counted this installation. Stays after a no, so that a later yes isn't "first ever"
    counted: Option<Day>,
    /// The device's own day on which that was settled
    settled: Option<Day>,
    tried_at: Option<i64>,
    /// When the server asked to stop
    stopped_at: Option<i64>,
    /// A message went out and nothing came back
    again: bool,
    today: Option<Uses>,
    /// The last earlier day of use, until it is told
    before: Option<Uses>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Uses {
    day: Day,
    version: String,
    /// How often each feature was used, by name: the order must not tell what came first. A map would add 4 KB to an app's
    /// download for what is a handful of names
    times: Vec<(String, u8)>,
}

/// What every message says about its app
#[derive(Debug, Clone)]
pub struct About {
    pub app: String,
    pub version: String,
    pub system: String,
    pub system_version: Option<String>,
}

#[derive(Debug)]
pub enum Answer {
    /// Counted, or refused for good
    Done {
        counted: bool,
    },
    /// The server's day is another one
    Day(Day),
    Stop,
    Later,
    NotSent,
    None,
}

impl Counting {
    /// Saying the same again changes nothing. A no forgets all use at once, but not whether a message may have arrived.
    pub fn allow(&mut self, yes: bool) {
        self.allowed = Some(yes);
        if !yes {
            (self.today, self.before) = (None, None);
        }
    }

    /// The app is in use on this day.
    pub fn open(&mut self, day: Day, version: &str) {
        if self.allowed != Some(true) || self.today.as_ref().is_some_and(|uses| uses.day == day && uses.version == version) {
            return;
        }
        let last = self.today.replace(Uses { day, version: version.into(), times: vec![] });
        if let Some(last) = last.filter(|last| last.day != day) {
            self.before = Some(last);
        }
    }

    /// False if that changes nothing any more.
    pub fn used(&mut self, day: Day, version: &str, feature: &str) -> bool {
        self.open(day, version);
        let Some(uses) = self.today.as_mut().filter(|_| self.allowed == Some(true)) else { return false };
        let known = uses.times.binary_search_by(|(name, _)| name.as_str().cmp(feature)).unwrap_or_else(|place| {
            uses.times.insert(place, (feature.into(), 0));
            place
        });
        let times = &mut uses.times[known].1;
        let more = *times < 21; // The highest step begins there
        *times += more as u8;
        more
    }

    pub fn is_due(&self, now: i64) -> bool {
        self.allowed == Some(true)
            && self.settled != Some(day_of(now))
            && !is_within(self.tried_at, HOUR, now)
            && !is_within(self.stopped_at, THIRTY_DAYS, now)
    }

    /// The message for a day, or None if the server has counted that one.
    pub fn message(&self, day: Day, about: &About) -> Option<Count> {
        if self.counted == Some(day) {
            return None;
        }
        let date = date(day);
        let last = self.counted.map(self::date);
        let monday = |date: Date| date - Duration::days(date.weekday().number_days_from_monday().into());
        let mut first = vec![];
        if last.is_none_or(|last| monday(last) != monday(date)) {
            first.push("week");
        }
        if last.is_none_or(|last| (last.year(), last.month()) != (date.year(), date.month())) {
            first.push("month");
        }
        if last.is_none() {
            first.push("ever");
        }
        let used = self.before.as_ref().filter(|before| before.version == about.version);
        let step = |times: u8| match times {
            0..=1 => "1",
            2..=5 => "2-5",
            6..=20 => "6-20",
            _ => "21+",
        };
        let mut message = Count {
            v: 1,
            app: about.app.clone(),
            version: about.version.clone(),
            system: about.system.clone(),
            system_version: about.system_version.clone(),
            day: text_of(day),
            first,
            used: used.map(|uses| uses.times.iter().map(|(feature, times)| (feature.clone(), step(*times))).collect()),
            again: self.again,
        };
        // The server takes 4,096 bytes, and a later try may have to add `again`. Only a part of the features would look like all
        if json(&message).len() + r#","again":true"#.len() > 4096 {
            message.used = None;
        }
        Some(message)
    }

    /// Before each message goes out, and only if this is true. Should the app end before the answer, the next message says that
    /// this one may have arrived. `asked` is as in `answered`.
    pub fn sending(&mut self, asked: &Counting, now: i64) -> bool {
        // There may have been a no since the first try, and even another yes. Then the use it tells of is forgotten
        let still = self.allowed == Some(true) && self.before == asked.before;
        if still {
            self.tried_at = Some(now);
            self.again = true;
        }
        still
    }

    /// `asked` is what the state was when the message was made.
    pub fn answered(&mut self, asked: &Counting, day: Day, now: i64, answer: &Answer) {
        self.again = asked.again;
        match answer {
            Answer::Done { counted } => {
                self.settled = Some(day_of(now));
                self.again = false;
                if *counted {
                    self.counted = Some(day);
                }
                if self.before == asked.before {
                    self.before = None;
                }
            }
            Answer::Day(theirs) if self.counted == Some(*theirs) => self.settled = Some(day_of(now)),
            Answer::Stop => self.stopped_at = Some(now),
            Answer::None => self.again = true,
            Answer::Day(_) | Answer::Later | Answer::NotSent => {}
        }
    }
}

/// Also not when the clock was set back since, or a wrong date would stop everything until it comes.
pub fn is_within(since: Option<i64>, seconds: i64, now: i64) -> bool {
    since.is_some_and(|since| (0..seconds).contains(&(now - since)))
}

pub fn day_of(seconds: i64) -> Day {
    seconds.div_euclid(24 * HOUR) as Day
}

fn date(day: Day) -> Date {
    // A clock can be set to anything, but a date has an end
    EPOCH.checked_add(Duration::days(day.into())).unwrap_or(Date::MAX)
}

pub fn text_of(day: Day) -> String {
    let date = date(day);
    format!("{:04}-{:02}-{:02}", date.year(), u8::from(date.month()), date.day())
}

pub fn day_from(text: &str) -> Option<Day> {
    let mut parts = text.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    let month = Month::try_from(month.parse::<u8>().ok()?).ok()?;
    let date = Date::from_calendar_date(year.parse().ok()?, month, day.parse().ok()?).ok()?;
    Some((date - EPOCH).whole_days() as Day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::tests::sample;
    use serde_json::{Value, json};

    fn at(day: &str) -> i64 {
        day_from(day).unwrap() as i64 * 24 * HOUR + 12 * HOUR
    }

    /// An app that is opened, and a server that says what day it is
    struct Phone {
        counting: Counting,
        about: About,
    }

    impl Phone {
        fn new() -> Phone {
            let mut counting = Counting::default();
            counting.allow(true);
            let text = |text: &str| text.to_owned();
            let about =
                About { app: text("example"), version: text("1.4.0"), system: text("android"), system_version: Some(text("16")) };
            Phone { counting, about }
        }

        fn used(&mut self, day: &str, feature: &str, times: usize) {
            for _ in 0..times {
                self.counting.used(day_from(day).unwrap(), &self.about.version, feature);
            }
        }

        /// What arrives when the app is opened at noon and answered like this
        fn open(&mut self, day: &str, answer: Answer) -> Option<Value> {
            self.open_at(at(day), answer)
        }

        fn open_at(&mut self, now: i64, answer: Answer) -> Option<Value> {
            self.counting.open(day_of(now), &self.about.version);
            if !self.counting.is_due(now) {
                return None;
            }
            let asked = self.counting.clone();
            let message = asked.message(day_of(now), &self.about)?;
            assert!(self.counting.sending(&asked, now));
            self.counting.answered(&asked, day_of(now), now, &answer);
            Some(serde_json::to_value(message).unwrap())
        }
    }

    const YES: Answer = Answer::Done { counted: true };

    #[test]
    fn messages_are_like_the_samples() {
        let mut phone = Phone::new();
        phone.used("2026-12-21", "scan", 1);
        assert_eq!(phone.open("2026-12-21", YES).unwrap()["used"], Value::Null, "nothing before the first day");
        phone.used("2026-12-27", "scan", 7);
        phone.used("2026-12-27", "export", 1);
        phone.open("2026-12-27", YES);
        assert_eq!(phone.open("2026-12-28", YES).unwrap(), sample("count/accepted/usual"));

        let mut phone = Phone::new();
        assert_eq!(phone.open("2026-12-28", YES).unwrap(), sample("count/accepted/first-ever"));
        phone.counting.counted = day_from("2026-12-28");
        phone.counting.settled = None;
        phone.open("2026-12-29", YES);
        assert_eq!(phone.open("2026-12-30", YES).unwrap()["first"], json!([]));
        assert_eq!(phone.counting.message(0, &phone.about).unwrap().used, None, "told already");
    }

    #[test]
    fn once_a_day_and_after_an_hour() {
        let mut phone = Phone::new();
        let noon = at("2026-12-28");
        assert!(phone.open_at(noon, Answer::Later).is_some());
        assert!(phone.open_at(noon + HOUR - 1, YES).is_none());
        assert_eq!(phone.open_at(noon + HOUR, YES).unwrap().get("again"), None, "a server that says later has counted nothing");
        assert!(phone.open_at(noon + 9 * HOUR, YES).is_none());
        assert!(phone.open_at(noon - 24 * HOUR, Answer::Later).is_some(), "a clock that is set back doesn't stop it");
    }

    #[test]
    fn a_possible_double_is_said_until_a_message_arrives() {
        let mut phone = Phone::new();
        assert_eq!(phone.open("2026-12-26", Answer::None).unwrap().get("again"), None);
        for answer in [Answer::NotSent, Answer::Later, Answer::Day(0), YES] {
            let noon =
                at("2026-12-27") + phone.counting.tried_at.map_or(0, |tried| (tried - at("2026-12-26")).max(0) % (24 * HOUR));
            assert_eq!(phone.open_at(noon + HOUR, answer).unwrap()["again"], true);
        }
        assert_eq!(phone.open("2026-12-28", YES).unwrap().get("again"), None);
        // The app ended before the answer, and the person said no and yes since
        phone.counting.sending(&phone.counting.clone(), at("2026-12-29"));
        phone.counting.allow(false);
        phone.counting.allow(true);
        assert_eq!(phone.open("2026-12-30", YES).unwrap()["again"], true);
    }

    #[test]
    fn the_servers_day_decides() {
        let mut phone = Phone::new();
        phone.open("2026-12-27", YES); // A Sunday
        // The clock is ahead: this is still the 27th for the server, which has counted it
        phone.open("2026-12-28", Answer::Day(day_from("2026-12-27").unwrap()));
        assert_eq!(phone.counting.settled, day_from("2026-12-28"));
        assert!(phone.counting.message(day_from("2026-12-27").unwrap(), &phone.about).is_none());
        // The clock is behind: the resend is for the new week, month and year
        let message = phone.counting.message(day_from("2027-01-01").unwrap(), &phone.about).unwrap();
        assert_eq!((message.day.as_str(), message.first), ("2027-01-01", vec!["week", "month"]));
    }

    #[test]
    fn a_stop_holds_for_thirty_days() {
        let mut phone = Phone::new();
        phone.open("2026-12-01", Answer::Stop);
        assert!(phone.open("2026-12-30", YES).is_none());
        assert!(phone.open("2026-12-31", YES).is_some());
    }

    #[test]
    fn nothing_is_kept_without_a_yes() {
        let mut counting = Counting::default();
        assert!(!counting.used(1, "1", "scan"));
        assert_eq!((counting.clone(), counting.is_due(0)), (Counting::default(), false));

        let mut phone = Phone::new();
        phone.used("2026-12-27", "scan", 3);
        phone.open("2026-12-28", Answer::Day(day_from("2026-12-29").unwrap()));
        let asked = phone.counting.clone();
        assert!(asked.message(day_from("2026-12-29").unwrap(), &phone.about).unwrap().used.is_some());
        phone.counting.allow(false);
        assert!(!phone.counting.sending(&asked, at("2026-12-28")));
        phone.counting.allow(true);
        assert!(!phone.counting.sending(&asked, at("2026-12-28")), "a new yes isn't for what was forgotten");
        phone.counting.allow(false);
        assert_eq!((&phone.counting.today, &phone.counting.before), (&None, &None));
        phone.counting.answered(&asked, day_from("2026-12-28").unwrap(), at("2026-12-28"), &YES); // It was out already
        assert!(phone.open("2026-12-29", YES).is_none());
        phone.counting.allow(true);
        assert_eq!(phone.open("2026-12-29", YES).unwrap()["first"], json!([]), "not new, after a no and a yes");
    }

    #[test]
    fn features_go_in_steps_and_only_with_their_version() {
        let mut phone = Phone::new();
        for (feature, times) in [("a", 1), ("b", 2), ("c", 20), ("d", 500)] {
            phone.used("2026-12-27", feature, times);
        }
        assert!(!phone.counting.used(day_from("2026-12-27").unwrap(), "1.4.0", "d"), "no need to write that down");
        let mut updated =
            Phone { counting: phone.counting.clone(), about: About { version: "1.5.0".into(), ..phone.about.clone() } };
        assert_eq!(phone.open("2026-12-28", YES).unwrap()["used"], json!({"a": "1", "b": "2-5", "c": "6-20", "d": "21+"}));
        assert_eq!(updated.open("2026-12-28", YES).unwrap().get("used"), None);
    }

    #[test]
    fn the_order_of_use_is_not_told() {
        let count = |features: [&str; 2]| {
            let mut phone = Phone::new();
            for feature in features {
                phone.used("2026-12-27", feature, 1);
            }
            phone.counting.open(day_from("2026-12-28").unwrap(), "1.4.0");
            json(&phone.counting.message(day_from("2026-12-28").unwrap(), &phone.about).unwrap())
        };
        assert!(count(["scan", "export"]).contains(r#""used":{"export":"1","scan":"1"}"#));
        assert_eq!(count(["scan", "export"]), count(["export", "scan"]));
    }

    #[test]
    fn a_count_always_fits() {
        let mut phone = Phone::new();
        for i in 0..100 {
            phone.used("2026-12-27", &format!("a-feature-with-quite-a-long-name-{i}"), 1);
        }
        assert_eq!(phone.open("2026-12-28", YES).unwrap().get("used"), None);
    }

    #[test]
    fn days_and_their_text() {
        assert_eq!((day_from("1970-01-01"), day_from("2026-12-28").map(text_of)), (Some(0), Some("2026-12-28".into())));
        assert_eq!((day_from("2026-02-30"), day_from("soon")), (None, None));
        assert_eq!(text_of(Day::MAX), "9999-12-31");
        assert_eq!(day_of(-1), -1);
    }
}
