//! Lets an app report crashes and count its use, only after a yes and without tracking anyone.
//!
//! [`SaySo::start`] first of all, then [`SaySo::came_to_front`] whenever the app does. README.md shows the rest.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod android;
#[cfg(any(target_os = "android", target_os = "linux"))]
mod catch;
mod counting;
mod file;
#[cfg(target_os = "linux")]
mod linux;
mod messages;
mod reports;

#[cfg(target_os = "linux")]
pub use linux::Linux;
pub use reports::Reporting;

use counting::{About, Answer, Counting, day_from, day_of, text_of};
use file::{Kept, lock};
use messages::{Crash, Message, Mistake, Place, version};
use reports::Reports;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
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
    /// What [`SaySo::origin`] was then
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
        format!("{} {} {}", self.version, self.build, self.system_version)
    }

    fn read(text: &str) -> Option<Origin> {
        let mut parts = text.splitn(3, ' ').map(str::to_owned);
        let (version, build) = (parts.next().filter(|version| !version.is_empty())?, parts.next()?);
        Some(Origin { version, build, system_version: parts.next().unwrap_or_default() })
    }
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
    collected: Once,
    /// Whether the last two starts ended within seconds
    in_trouble: bool,
    started_before: bool,
    task_finished: AtomicBool,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl SaySo {
    /// Call it first of all, and once: what crashes earlier isn't noticed. `folder` is for this alone.
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn start(app: App, folder: String, platform: Arc<dyn Platform>) -> Arc<SaySo> {
        debug_assert!(is_name(&app.name), "the server refuses this name of an app: {}", app.name);
        let folder = PathBuf::from(folder);
        let _ = fs::create_dir_all(&folder);
        let device = platform.device();
        // Android keeps up to 128 bytes for it: 32, 32, 60 and what is between
        let system_version = device.version[..device.version.floor_char_boundary(60)].to_owned();
        let origin = Origin { version: version(&app.version), build: version(&app.build), system_version };
        #[cfg(any(target_os = "android", target_os = "linux"))]
        if !device.notes_native_crashes {
            catch::install(&folder, &origin);
        }

        let (counting, reports) =
            (Kept::<Counting>::new(folder.join("counting.json")), Kept::<Reports>::new(folder.join("reports.json")));
        let started_before = counting.change(|counting| std::mem::replace(&mut counting.started_before, true)).unwrap_or(false);
        let short_starts = reports.change(|reports| {
            reports.short_starts = reports.short_starts.saturating_add(1);
            reports.short_starts - 1
        });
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
            collected: Once::new(),
            in_trouble: short_starts.unwrap_or(0) >= 2,
            started_before,
            task_finished: AtomicBool::new(false),
        });
        let started = say_so.clone();
        thread::spawn(move || {
            thread::sleep(SHORT_START);
            let _ = started.reports.change(|reports| reports.short_starts = 0);
        });
        say_so
    }

    /// Call it at the start and whenever the app comes back. Sends what is due, on a thread of its own.
    pub fn came_to_front(self: Arc<Self>) {
        thread::spawn(move || {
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

    /// Closing the question is a no. Either answer can be changed at any time.
    pub fn set_counts(self: Arc<Self>, yes: bool) {
        let _ = self.counting.change(|counting| counting.allow(yes));
        if yes {
            self.came_to_front();
        }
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
        serde_json::to_string_pretty(&message).expect("plain data")
    }

    pub fn reporting(&self) -> Reporting {
        self.reports.read().reporting
    }

    pub fn set_reporting(&self, reporting: Reporting) {
        let _ = self.reports.change(|reports| reports.choose(reporting));
    }

    /// The newest crash that the person hasn't decided about. The first call reads the system's records, which takes some
    /// milliseconds, so not on the thread for the screen.
    pub fn crash_to_ask_about(&self) -> Option<Report> {
        self.collect();
        self.reports.read().undecided().map(shown)
    }

    /// True after two starts in a row that failed. Then ask before anything else loads, or the person never gets to answer.
    pub fn should_ask_first(&self) -> bool {
        self.in_trouble && self.crash_to_ask_about().is_some()
    }

    /// The person agreed to a report from [`Self::crash_to_ask_about`] or [`Self::describe_problem`].
    pub fn send_report(self: Arc<Self>, id: &str, note: Option<String>) {
        let _ = self.reports.change(|reports| reports.approve(id, note.as_deref()));
        thread::spawn(move || self.send_reports());
    }

    pub fn discard_report(&self, id: &str) {
        let _ = self.reports.change(|reports| reports.discard(id));
    }

    /// A report about a problem that the person describes, to be shown and then sent. None if the text is empty.
    pub fn describe_problem(&self, note: &str) -> Option<Report> {
        let crash = Crash { source: "person", kind: "problem", ..Default::default() };
        let mut message = self.message(self.origin.clone(), now(), crash);
        if !message.set_note(note) {
            return None;
        }
        let report = shown(&message);
        self.reports.change(|reports| reports.draft(message)).ok()?;
        Some(report)
    }

    /// Notes an exception that nobody caught, for the next start. `source` is what noted it, such as `kotlin`.
    pub fn threw(&self, source: &str, errors: Vec<Thrown>) {
        let place = |function: Function| Place::named(&function.name, function.line);
        let errors =
            errors.into_iter().map(|error| Mistake { kind: error.name, stack: error.stack.into_iter().map(place).collect() });
        let mut message =
            self.message(self.origin.clone(), now(), Crash { kind: "exception", errors: errors.collect(), ..Default::default() });
        message.source = source.into();
        let _ = self.reports.change(|reports| reports.add(message));
    }

    /// For the system to keep with its own record of a crash, at most 128 bytes.
    pub fn origin(&self) -> Vec<u8> {
        self.origin.text().into_bytes()
    }
}

impl SaySo {
    /// Makes reports of what happened before this start.
    fn collect(&self) {
        self.collected.call_once(|| {
            #[cfg(any(target_os = "android", target_os = "linux"))]
            let mut found = catch::collect(&self.folder);
            #[cfg(not(any(target_os = "android", target_os = "linux")))]
            let mut found = vec![];

            let seen = self.reports.read().seen;
            let recorded = self.platform.crashes(seen);
            let newest = recorded.iter().map(|crash| crash.at).max().unwrap_or(seen);
            for SystemCrash { at, origin, hang, record } in recorded {
                let crash = if hang { android::hang(&String::from_utf8_lossy(&record)) } else { android::native_crash(&record) };
                // Without an origin it is from before the app had this crate, and nobody knows from which version
                if let (Some(origin), Some(crash)) = (str::from_utf8(&origin).ok().and_then(Origin::read), crash) {
                    found.push((origin, at / 1000, crash));
                }
            }
            let _ = self.reports.change(|reports| {
                reports.seen = newest;
                reports.drop_drafts();
                for (origin, at, crash) in found {
                    reports.add(self.message(origin, at, crash));
                }
            });
        });
    }

    fn message(&self, origin: Origin, at: i64, crash: Crash) -> Message {
        let mut random = [0; 16];
        getrandom::fill(&mut random).expect("a system without random numbers");
        let mut message = Message {
            v: 1,
            id: random.iter().map(|byte| format!("{byte:02x}")).collect(),
            app: self.about.app.clone(),
            version: origin.version,
            build: origin.build,
            system: self.device.system.clone(),
            system_version: Some(origin.system_version),
            device: self.device.model.clone(),
            arch: std::env::consts::ARCH.into(),
            lib: env!("CARGO_PKG_VERSION").into(),
            source: crash.source.into(),
            kind: crash.kind.into(),
            day: text_of(day_of(at)),
            times: 1,
            modules: crash.modules,
            errors: crash.errors,
            note: None,
        };
        message.fit();
        message
    }

    /// One at a time, over all windows and processes of the app.
    fn send_count(&self) {
        let Ok(_alone) = lock(self.folder.join("sending.lock")) else { return };
        let now = now();
        let asked = self.counting.change(|counting| {
            counting.open(day_of(now), &self.origin.version);
            let asked = counting.is_due(now).then(|| counting.clone());
            if asked.is_some() {
                counting.sending(now);
            }
            asked
        });
        // Not if that couldn't be written down: it would be sent again and again
        let Ok(Some(asked)) = asked else { return };
        let mut day = day_of(now);
        for _ in 0..2 {
            let answer = match asked.message(day, &self.about) {
                Some(message) => self.post("count", serde_json::to_vec(&message).expect("plain data")),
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

fn shown(message: &Message) -> Report {
    Report { id: message.id.clone(), text: message.pretty() }
}

fn is_name(text: &str) -> bool {
    (1..=40).contains(&text.len()) && text.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64)
}
