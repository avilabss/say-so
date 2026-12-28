//! Lets an app report crashes and count its use, only after a yes and without tracking anyone.
//!
//! [`SaySo::start`] first of all, then [`SaySo::came_to_front`] whenever the app does. README.md shows the rest.
#[cfg(any(target_os = "android", test))]
mod android;
#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(any(target_os = "android", target_os = "linux", windows))]
mod catch;
mod counting;
mod file;
#[cfg(target_os = "linux")]
mod linux;
mod messages;
#[cfg(any(target_os = "android", target_os = "linux", windows))]
mod note;
mod reports;
#[cfg(windows)]
mod windows;

#[cfg(target_vendor = "apple")]
pub use apple::{Offset, Recorded};
#[cfg(target_os = "linux")]
pub use linux::Linux;
pub use reports::Reporting;
#[cfg(windows)]
pub use windows::{ThrownAt, Windows};

use counting::{About, Answer, Counting, day_from, day_of, text_of};
use file::{Kept, lock};
use messages::{Crash, Details, Message, Mistake, Place, json, pretty, version};
use reports::Reports;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fs, thread};

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

/// An app that ends sooner than that has probably crashed while it started
const SHORT_START: Duration = Duration::from_secs(10);

/// Which app this is, and where its messages go
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct App {
    /// Such as `https://reports.example.org`
    pub server: String,
    /// 1 to 40 of `a-z 0-9 _ -`, the same on all systems
    pub name: String,
    /// As it is announced to the server
    pub version: String,
    pub build: String,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Device {
    /// `android`, `ios`, `ipados`, `linux`, `macos` or `windows`
    pub system: String,
    pub version: String,
    /// What a count says. None where so few have the same that it could point at one person
    pub main_version: Option<u8>,
    pub model: Option<String>,
    /// The system does, so [`Platform::crashes`] tells of panics as well
    pub notes_native_crashes: bool,
}

/// What each system does its own way
#[cfg_attr(feature = "uniffi", uniffi::export(with_foreign))]
pub trait Platform: Send + Sync {
    fn device(&self) -> Device;
    /// Sends JSON, with the fixed `User-Agent` "say-so", no cookies, no language, and without following a redirect.
    fn post(&self, url: String, body: Vec<u8>) -> Posted;
    /// What the system noted later than this, in milliseconds since 1970.
    fn crashes(&self, after: i64) -> Vec<SystemCrash>;
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Posted {
    Answered {
        status: u16,
        body: Vec<u8>,
    },
    /// It certainly never arrived, as there was no connection
    NotSent,
    /// It may have arrived
    NoAnswer,
}

/// The system's own record of a crash
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SystemCrash {
    pub at: i64,
    /// What [`SaySo::origin`] was then. Windows keeps none, so there it names the process
    pub origin: Vec<u8>,
    pub hang: bool,
    pub record: Vec<u8>,
}

/// An exception that nobody caught, or its cause
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Thrown {
    /// The name of its class. Never its message, which often holds the name of a file
    pub name: String,
    pub stack: Vec<Function>,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Function {
    pub name: String,
    pub line: Option<u32>,
}

/// A report for the person to look at
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Report {
    /// Worth showing after it was sent: with it, a person can ask to have the report deleted
    pub id: String,
    /// All of what would be sent
    pub text: String,
}

/// What was running when something happened, which an update may have changed since
#[derive(Debug, Clone, PartialEq)]
struct Origin {
    version: String,
    build: String,
    system_version: String,
}

impl Origin {
    fn text(&self) -> String {
        format!("say-so {} {} {}", self.version, self.build, self.system_version)
    }

    fn read(text: &str) -> Option<Origin> {
        // On Android, an earlier version of the app may have kept something else there
        let mut parts = text.strip_prefix("say-so ")?.splitn(3, ' ').map(str::to_owned);
        let (version, build) = (parts.next()?, parts.next()?);
        Some(Origin { version, build, system_version: parts.next().unwrap_or_default() })
    }
}

/// The crash in a [`SystemCrash::record`].
#[cfg(any(target_os = "android", test))]
fn read(hang: bool, record: &[u8]) -> Option<Crash> {
    if hang { android::hang(&String::from_utf8_lossy(record)) } else { android::native_crash(record) }
}

#[cfg(all(windows, not(test)))]
fn read(_: bool, record: &[u8]) -> Option<Crash> {
    note::read(str::from_utf8(record).ok()?.lines())
}

/// The others have none to ask for
#[cfg(not(any(target_os = "android", windows, test)))]
fn read(_: bool, _: &[u8]) -> Option<Crash> {
    None
}

#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct SaySo {
    server: String,
    about: About,
    origin: Origin,
    device: Device,
    platform: Arc<dyn Platform>,
    folder: PathBuf,
    counting: Kept<Counting>,
    reports: Kept<Reports>,
    /// Problems that the person described and hasn't agreed to send. Not in a file, where another window of the app, or the
    /// next start, would find them
    drafts: Mutex<Vec<Message>>,
    collected: Once,
    /// Whether the last two starts ended within seconds
    in_trouble: bool,
    started_before: bool,
    task_finished: AtomicBool,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl SaySo {
    /// Call it first of all, and once: what crashes earlier isn't noticed. `folder` is for this alone.
    /// It never fails: where nothing can be written, nothing is counted or reported.
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn start(app: App, folder: String, platform: Arc<dyn Platform>) -> Arc<SaySo> {
        debug_assert!(is_name(&app.name), "the server refuses this name of an app: {}", app.name);
        let folder = PathBuf::from(folder);
        let _ = fs::create_dir_all(&folder);
        let device = platform.device();
        // Android keeps up to 128 bytes of `Origin::text`: 7 before the version, 32 for it, 32 for the build, 2 between
        let system_version = device.version[..device.version.floor_char_boundary(55)].to_owned();
        let origin = Origin { version: version(&app.version), build: version(&app.build), system_version };
        #[cfg(any(target_os = "android", target_os = "linux", windows))]
        if !device.notes_native_crashes {
            catch::install(&folder, &origin);
        }

        let (counting, reports) =
            (Kept::<Counting>::new(folder.join("counting.json")), Kept::<Reports>::new(folder.join("reports.json")));
        let started_before = counting.change(|counting| std::mem::replace(&mut counting.started_before, true)).unwrap_or(false);
        let short_starts = reports
            .change(|reports| {
                #[cfg(windows)]
                reports.started(catch::this_process(), origin.text());
                // Versions before the first release kept described problems here that nobody had agreed to send
                reports.waiting.retain(|waiting| waiting.approved || waiting.message.kind != "problem");
                reports.short_starts = reports.short_starts.saturating_add(1);
                reports.short_starts - 1
            })
            .unwrap_or_default();
        let say_so = Arc::new(SaySo {
            server: app.server.trim_end_matches('/').to_owned(),
            about: About {
                app: app.name,
                version: origin.version.clone(),
                system: device.system.clone(),
                system_version: device
                    .main_version
                    .filter(|version| (1..=99).contains(version))
                    .map(|version| version.to_string()),
            },
            origin,
            device,
            platform,
            folder,
            counting,
            reports,
            drafts: Mutex::default(),
            collected: Once::new(),
            in_trouble: short_starts >= 2,
            started_before,
            task_finished: AtomicBool::new(false),
        });
        let started = say_so.clone();
        aside(move || {
            thread::sleep(SHORT_START);
            let _ = started.reports.change(|reports| reports.short_starts = 0);
        });
        say_so
    }

    /// Call it at the start and whenever the app comes back. Sends what is due, on a thread of its own.
    pub fn came_to_front(self: Arc<Self>) {
        aside(move || {
            self.collect();
            self.send_count();
            self.send_reports();
        });
    }

    /// Whether to show the question now: after the first finished task, at the latest at the second start.
    pub fn should_ask_to_count(&self) -> bool {
        (self.started_before || self.task_finished.load(Ordering::Relaxed)) && self.counts().is_none()
    }

    /// The person has done with the app what it is for.
    pub fn finished_a_task(&self) {
        self.task_finished.store(true, Ordering::Relaxed);
    }

    /// The person's answer, None before there is one.
    pub fn counts(&self) -> Option<bool> {
        self.counting.read().allowed
    }

    /// Closing the question is a no. Either answer can be changed at any time. False if it couldn't be written down, such as on
    /// a full disk: then say so in the settings. A no still counts until the app ends.
    pub fn set_counts(self: Arc<Self>, yes: bool) -> bool {
        if !yes {
            return self.counting.withdraw(|counting| counting.allow(false)).is_ok();
        }
        let is_kept = self.counting.change(|counting| counting.allow(true)).is_ok();
        self.came_to_front();
        is_kept
    }

    /// Counts a use, if the person said yes. The server has to know the name.
    pub fn used(&self, feature: &str) {
        debug_assert!(is_name(feature), "the server refuses this name of a feature: {feature}");
        let day = day_of(now());
        // Asked first, as most uses change nothing and need no lock
        if self.counting.read().used(day, &self.origin.version, feature) {
            let _ = self.counting.change(|counting| counting.used(day, &self.origin.version, feature));
        }
    }

    /// What would be sent today, for the person to see. Without a yes yet, as it would be with one.
    pub fn example_count(&self) -> String {
        let mut counting = self.counting.read();
        if counting.allowed != Some(true) {
            counting.allow(true);
        }
        let day = day_of(now());
        counting.open(day, &self.origin.version);
        let message = counting.message(day, &self.about).or_else(|| Counting::default().message(day, &self.about));
        pretty(&json(&message))
    }

    pub fn reporting(&self) -> Reporting {
        self.reports.read().reporting
    }

    /// False as with [`Self::set_counts`].
    pub fn set_reporting(&self, reporting: Reporting) -> bool {
        match reporting {
            Reporting::Always => self.reports.change(|reports| reports.choose(reporting)),
            Reporting::Ask | Reporting::Never => self.reports.withdraw(|reports| reports.choose(reporting)),
        }
        .is_ok()
    }

    /// The newest crash that the person hasn't decided about. The first call reads the system's records, which takes some
    /// milliseconds, so not on the thread for the screen.
    pub fn crash_to_ask_about(&self) -> Option<Report> {
        self.collect();
        self.reports.read().undecided().map(shown)
    }

    /// True after two starts in a row that failed. Then ask before anything else loads, or the person never gets to answer.
    pub fn should_ask_first(&self) -> bool {
        // MetricKit mostly tells of a crash within 0.1 s, but nothing says that there was none. After a second in all, a person
        // would take the app for stuck, and it asks a little later instead
        let tries = if cfg!(target_vendor = "apple") { 20 } else { 1 };
        self.in_trouble
            && (0..tries).any(|i| {
                thread::sleep(Duration::from_millis(if i > 0 { 50 } else { 0 }));
                self.crash_to_ask_about().is_some()
            })
    }

    /// The person agreed to a report from [`Self::crash_to_ask_about`] or [`Self::describe_problem`]. False if that couldn't be
    /// written down, such as on a full disk. Then nothing is sent, and it can be tried again.
    pub fn send_report(self: Arc<Self>, id: &str, note: Option<String>) -> bool {
        let draft = self.take_draft(id);
        let result = self.reports.change(|reports| match draft.clone() {
            Some(mut draft) => {
                draft.set_note(note.as_deref().unwrap_or_default());
                reports.add_problem(draft);
            }
            None => reports.approve(id, note.as_deref()),
        });
        let is_kept = result.is_ok();
        if is_kept {
            aside(move || self.send_reports());
        } else {
            self.drafts().extend(draft);
        }
        is_kept
    }

    pub fn discard_report(&self, id: &str) {
        self.take_draft(id);
        let _ = self.reports.change(|reports| reports.discard(id));
    }

    /// A report about a problem that the person describes, to be shown and then sent. None if the text is empty.
    pub fn describe_problem(&self, note: &str) -> Option<Report> {
        let crash = Crash { source: "person".into(), kind: "problem", ..Default::default() };
        let mut message = self.message(self.origin.clone(), now(), crash);
        if !message.set_note(note) {
            return None;
        }
        let report = shown(&message);
        self.drafts().push(message);
        Some(report)
    }

    /// Notes an exception that nobody caught, for the next start. `source` is what noted it, such as `kotlin`.
    pub fn threw(&self, source: &str, errors: Vec<Thrown>) {
        let place = |function: Function| Place::named(&function.name, function.line);
        let errors =
            errors.into_iter().map(|error| Mistake { kind: error.name, stack: error.stack.into_iter().map(place).collect() });
        let crash = Crash { source: source.into(), kind: "exception", errors: errors.collect(), ..Default::default() };
        let message = self.message(self.origin.clone(), now(), crash);
        let _ = self.reports.change(|reports| reports.add(message));
    }

    /// For the system to keep with its own record of a crash, at most 128 bytes.
    pub fn origin(&self) -> Vec<u8> {
        self.origin.text().into_bytes()
    }
}

impl SaySo {
    fn drafts(&self) -> MutexGuard<'_, Vec<Message>> {
        self.drafts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take_draft(&self, id: &str) -> Option<Message> {
        let mut drafts = self.drafts();
        let draft = drafts.iter().position(|draft| draft.id == id)?;
        Some(drafts.remove(draft))
    }

    /// Makes reports of what happened before this start.
    fn collect(&self) {
        self.collected.call_once(|| {
            // Another process may have taken a note away and not yet said so, while the log still has that crash. Without the
            // lock, all stays where it is until the next start
            #[cfg(windows)]
            let Ok(_alone) = lock(self.folder.join("collecting.lock")) else { return };
            #[cfg(any(target_os = "android", target_os = "linux", windows))]
            let noted = catch::collect(&self.folder);
            #[cfg(not(any(target_os = "android", target_os = "linux", windows)))]
            let noted: Vec<(String, Origin, i64, Crash)> = vec![];

            let recorded = self.platform.crashes(self.reports.read().seen).into_iter();
            let recorded: Vec<_> = recorded
                .map(|SystemCrash { at, origin, hang, record }| {
                    (at, String::from_utf8(origin).unwrap_or_default(), read(hang, &record))
                })
                .collect();
            let _ = self.reports.change(|reports| {
                let mut found = vec![];
                for (_process, origin, at, crash) in noted {
                    // The log has it too, and says less
                    #[cfg(windows)]
                    reports.crashed(&_process);
                    found.push((at * 1000, origin, crash));
                }
                let seen = reports.seen;
                for (at, origin, crash) in recorded {
                    if at <= seen {
                        continue; // Another process of the app was faster
                    }
                    reports.seen = reports.seen.max(at);
                    #[cfg(windows)]
                    let origin = reports.crashed(&origin).unwrap_or(origin);
                    // Without an origin it is from before the app had this crate, and nobody knows from which version
                    if let Some((origin, crash)) = Origin::read(&origin).zip(crash) {
                        found.push((at, origin, crash));
                    }
                }
                // The oldest first. A sort would add 2 KB to an app's download, and Android keeps 16 per app
                while let Some(oldest) = (0..found.len()).min_by_key(|i| found[*i].0) {
                    let (at, origin, crash) = found.swap_remove(oldest);
                    reports.add(self.message(origin, at / 1000, crash));
                }
            });
        });
    }

    fn message(&self, origin: Origin, at: i64, crash: Crash) -> Message {
        let mut random = [0; 16];
        getrandom::fill(&mut random).expect("a system without random numbers");
        let details = Details {
            v: 1,
            app: self.about.app.clone(),
            version: origin.version,
            build: origin.build,
            system: self.device.system.clone(),
            system_version: Some(origin.system_version),
            device: self.device.model.clone(),
            arch: std::env::consts::ARCH.into(),
            lib: env!("CARGO_PKG_VERSION").into(),
            source: crash.source,
            modules: crash.modules,
            errors: crash.errors,
        };
        Message {
            id: random.iter().map(|byte| format!("{byte:02x}")).collect(),
            kind: crash.kind.into(),
            day: text_of(day_of(at)),
            times: 1,
            note: None,
            details: details.fit(),
        }
    }

    /// One at a time, over all windows and processes of the app.
    fn send_count(&self) {
        let Ok(_alone) = lock(self.folder.join("sending.lock")) else { return };
        let now = now();
        let asked = self.counting.change(|counting| {
            counting.open(day_of(now), &self.origin.version);
            counting.is_due(now).then(|| counting.clone())
        });
        let Ok(Some(asked)) = asked else { return };
        let mut day = day_of(now);
        for _ in 0..2 {
            let answer = match asked.message(day, &self.about) {
                Some(message) => {
                    // Not if that can't be written down: it would be sent again and again
                    if !self.counting.change(|counting| counting.sending(&asked, now)).unwrap_or(false) {
                        return;
                    }
                    self.post("count", json(&message).into_bytes())
                }
                None => Answer::Day(day), // The server has counted that day
            };
            let _ = self.counting.change(|counting| counting.answered(&asked, day, now, &answer));
            match answer {
                Answer::Day(theirs) if theirs != day => day = theirs,
                _ => return,
            }
        }
    }

    fn send_reports(&self) {
        let Ok(_alone) = lock(self.folder.join("sending.lock")) else { return };
        let now = now();
        for message in self.reports.change(|reports| reports.due(now)).unwrap_or_default() {
            if !self.reports.read().may_send(&message.id) {
                continue; // Taken back while the one before was on its way
            }
            let answer = self.post("report", message.text().into_bytes());
            let _ = self.reports.change(|reports| reports.answered(&message.id, now, &answer));
            if !matches!(answer, Answer::Done { .. } | Answer::Later) {
                return;
            }
        }
    }

    fn post(&self, what: &str, body: Vec<u8>) -> Answer {
        let (status, body) = match self.platform.post(format!("{}/{what}", self.server), body) {
            Posted::Answered { status, body } => {
                (status, serde_json::from_str::<Value>(&String::from_utf8_lossy(&body)).unwrap_or_default())
            }
            Posted::NotSent => return Answer::NotSent,
            Posted::NoAnswer => return Answer::None,
        };
        match status {
            200..300 => Answer::Done { counted: true },
            400 | 413 => Answer::Done { counted: false },
            409 => body["day"].as_str().and_then(day_from).map_or(Answer::Later, Answer::Day),
            410 if body["stop"] == what => Answer::Stop,
            _ => Answer::Later,
        }
    }
}

/// On a thread of its own
fn aside(work: impl FnOnce() + Send + 'static) {
    thread::spawn(Box::new(work) as Box<dyn FnOnce() + Send>);
}

fn shown(message: &Message) -> Report {
    Report { id: message.id.clone(), text: pretty(&message.text()) }
}

fn is_name(text: &str) -> bool {
    (1..=40).contains(&text.len()) && text.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers like this, after doing something. Records what arrives
    struct Fake {
        meanwhile: Box<dyn Fn() + Send + Sync>,
        answer: Posted,
        arrived: Mutex<Vec<String>>,
        crashes: Vec<SystemCrash>,
    }

    impl Platform for Fake {
        fn device(&self) -> Device {
            Device {
                system: "android".into(),
                version: "16".into(),
                main_version: Some(16),
                model: None,
                notes_native_crashes: true,
            }
        }

        fn post(&self, url: String, _: Vec<u8>) -> Posted {
            self.arrived.lock().unwrap().push(url);
            (self.meanwhile)();
            self.answer.clone()
        }

        fn crashes(&self, _: i64) -> Vec<SystemCrash> {
            self.crashes.clone()
        }
    }

    fn start(name: &str, fake: Fake) -> (Arc<SaySo>, Arc<Fake>) {
        let app = App { server: "https://x".into(), name: "example".into(), version: "1.4.0".into(), build: "412".into() };
        let (folder, fake) = (folder(name), Arc::new(fake));
        (SaySo::start(app, folder.to_str().unwrap().into(), fake.clone()), fake)
    }

    fn folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("say-so-test-{}-{name}", std::process::id()))
    }

    fn hang(at: i64, function: &str) -> SystemCrash {
        let record = format!("\"main\" prio=5\n  at a.b.{function}(X:1)\n").into_bytes();
        SystemCrash { at, origin: b"say-so 1.3.0 400 15".into(), hang: true, record }
    }

    #[test]
    fn a_no_stops_what_has_not_gone_out() {
        let file = folder("no").join("reports.json");
        let meanwhile =
            Box::new(move || Kept::<Reports>::new(file.clone()).change(|reports| reports.choose(Reporting::Never)).unwrap());
        let now = now() * 1000;
        let crashes = vec![hang(now, "a"), hang(now - 1000, "b")];
        let answer = Posted::Answered { status: 503, body: vec![] };
        let (say_so, fake) = start("no", Fake { meanwhile, answer, arrived: Default::default(), crashes });
        say_so.set_reporting(Reporting::Always);
        say_so.collect();
        say_so.send_reports();
        assert_eq!(*fake.arrived.lock().unwrap(), ["https://x/report"]);

        let file = folder("no-count").join("counting.json");
        let meanwhile = Box::new(move || Kept::<Counting>::new(file.clone()).change(|counting| counting.allow(false)).unwrap());
        let answer = Posted::Answered { status: 409, body: br#"{"day":"2030-01-01"}"#.into() };
        let (say_so, fake) = start("no-count", Fake { meanwhile, answer, arrived: Default::default(), crashes: vec![] });
        say_so.counting.change(|counting| counting.allow(true)).unwrap();
        say_so.send_count();
        assert_eq!(*fake.arrived.lock().unwrap(), ["https://x/count"]);
        for name in ["no", "no-count"] {
            fs::remove_dir_all(folder(name)).unwrap();
        }
    }

    #[test]
    fn the_newest_crashes_stay_and_none_comes_twice() {
        let now = now() * 1000;
        // Android 11 gives them in the wrong order if they are more than 24 days apart
        let mut crashes: Vec<_> =
            ["d", "a", "c", "b", "a"].iter().zip(0..).map(|(name, ago)| hang(now - ago * 1000, name)).collect();
        crashes.swap(0, 3);
        let fake = || Fake {
            meanwhile: Box::new(|| ()),
            answer: Posted::NotSent,
            arrived: Default::default(),
            crashes: crashes.clone(),
        };
        let (say_so, _) = start("newest", fake());
        let (other, _) = start("newest", fake());
        say_so.collect();
        other.collect();
        let waiting = say_so.reports.read().waiting;
        let functions = waiting.iter().map(|waiting| waiting.message.text().split("a.b.").nth(1).unwrap()[..1].to_owned());
        assert_eq!(functions.collect::<String>(), "cad");
        assert_eq!(waiting.iter().map(|waiting| waiting.message.times).collect::<Vec<_>>(), [1, 2, 1]);
        assert!(waiting.iter().all(|waiting| waiting.message.details.contains(r#""version":"1.3.0""#)));
        fs::remove_dir_all(folder("newest")).unwrap();
    }

    #[test]
    fn a_problem_goes_after_a_yes_and_no_other_window_takes_it_away() {
        let fake = || Fake { meanwhile: Box::new(|| ()), answer: Posted::NotSent, arrived: Default::default(), crashes: vec![] };
        let (say_so, _) = start("draft", fake());
        say_so.set_reporting(Reporting::Always);
        let [first, second, third] =
            ["It is stuck", "It is slow", "Never mind"].map(|text| say_so.describe_problem(text).unwrap());
        let (other, _) = start("draft", fake());
        other.collect();
        say_so.discard_report(&third.id);
        // A folder in its place, so that it can't be written
        let new = folder("draft").join("reports.new");
        fs::create_dir(&new).unwrap();
        assert!(!say_so.clone().send_report(&first.id, None), "it says so, and can be tried again");
        fs::remove_dir(new).unwrap();
        say_so.send_reports();
        assert!(say_so.reports.read().waiting.is_empty());
        for (report, note) in [(&first, None), (&second, Some(String::new())), (&third, None)] {
            assert!(say_so.clone().send_report(&report.id, note));
        }
        let waiting = say_so.reports.read().waiting;
        let notes = waiting.iter().map(|waiting| (waiting.approved, waiting.message.note.as_deref().unwrap()));
        assert_eq!(notes.collect::<Vec<_>>(), [(true, "It is stuck"), (true, "It is slow")], "no more to say, but not less");
        // Those that send are still at it. One more is left, which `start` has waiting
        while Arc::strong_count(&say_so) > 2 {
            thread::yield_now();
        }
        fs::remove_dir_all(folder("draft")).unwrap();
    }

    #[test]
    fn a_problem_without_a_yes_from_an_earlier_version_is_never_sent() {
        fs::create_dir_all(folder("earlier")).unwrap();
        let waiting = |id, approved| {
            format!(
                r#"{{"approved":{approved},"message":{{"id":"{id}","kind":"problem","day":"2026-12-27","times":1,"note":"x","details":""}}}}"#
            )
        };
        let text = format!(r#"{{"reporting":"Always","waiting":[{},{}]}}"#, waiting("a", false), waiting("b", true));
        fs::write(folder("earlier").join("reports.json"), text).unwrap();
        let fake = Fake { meanwhile: Box::new(|| ()), answer: Posted::NotSent, arrived: Default::default(), crashes: vec![] };
        let (say_so, _) = start("earlier", fake);
        let waiting = say_so.reports.read().waiting;
        assert_eq!(waiting.iter().map(|waiting| waiting.message.id.as_str()).collect::<Vec<_>>(), ["b"]);
        fs::remove_dir_all(folder("earlier")).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn the_log_adds_what_nobody_noted() {
        let now = now() * 1000;
        let logged = |at, function, process: &str| SystemCrash { origin: process.into(), ..hang(at, function) };
        // The first start's crash, that of the second, which has a note, and that of somebody else
        let crashes = vec![logged(now - 1000, "a", "1-a"), logged(now + 500, "b", "2-b"), logged(now + 600, "c", "3-c")];
        let fake = Fake { meanwhile: Box::new(|| ()), answer: Posted::NotSent, arrived: Default::default(), crashes };
        let (say_so, _) = start("log", fake);
        for process in ["1-a", "2-b"] {
            say_so.reports.change(|reports| reports.started(process.into(), "say-so 1.2.0 300 10".into())).unwrap();
        }
        let note = format!("say-so 1.2.0 300 10\n{}\npanic-hook panic\n-\n", now / 1000);
        fs::write(folder("log").join("crash-2-b"), note).unwrap();
        say_so.collect();
        let waiting = say_so.reports.read().waiting;
        assert_eq!(waiting.iter().map(|waiting| waiting.message.kind.as_str()).collect::<Vec<_>>(), ["hang", "panic"]);
        assert!(waiting[0].message.details.contains(r#""version":"1.2.0""#));
        fs::remove_dir_all(folder("log")).unwrap();
    }

    #[test]
    fn an_origin_fits_and_is_told_from_other_texts() {
        let longest = Origin { version: "v".repeat(32), build: "b".repeat(32), system_version: "s".repeat(55) };
        assert_eq!((longest.text().len(), Origin::read(&longest.text())), (128, Some(longest.clone())));
        assert_eq!(Origin::read("what another library kept"), None);
    }
}
