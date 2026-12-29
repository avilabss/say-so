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
use messages::{Crash, Details, MOST_NOTE, Message, Mistake, Place, json, pretty, version};
use reports::{Reports, SHORT_START, Start};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fs, thread};

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

/// For a report to go out before the app may crash again, and all that comes before that. Android calls an app stuck after 5 seconds
const LONGEST_WAIT: Duration = Duration::from_secs(3);
/// For what the system knows of the last starts, if none of them is known to have crashed: they may all have been short looks. A
/// person doesn't notice as much, and it takes a few milliseconds
const LONGEST_LOOK: Duration = Duration::from_millis(100);
/// Between two looks whether something is done. Seldom enough to cost nothing, and nobody notices as little
const A_MOMENT: Duration = Duration::from_millis(5);
/// For another program to let go of a file that the screen is waiting for. Settings read two, and 0.1 seconds aren't noticed
const LONGEST_BLINK: Duration = Duration::from_millis(50);
/// MetricKit mostly tells of a crash within 0.1 s, but nothing says that there was none. After a second in all, a person would take
/// the app for stuck, and it asks a little later instead
#[cfg(target_vendor = "apple")]
const LONGEST_FOR_METRICKIT: Duration = Duration::from_millis(950);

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

/// What became of the person's yes to a report
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Submitted {
    /// It goes out now, or once there is a connection
    Accepted,
    /// It couldn't be written down, such as on a full disk. Nothing is sent, and it can be tried again
    NotSaved,
    /// Nothing waits for this answer any more, as another window of the app got one, or the crash is 30 days ago by now
    Gone,
}

/// What was running when something happened, which an update may have changed since
#[derive(Debug, Clone, PartialEq)]
struct Origin {
    version: String,
    build: String,
    system_version: String,
}

impl Origin {
    /// With the number of the start, which tells what the person had chosen then, and whether it was in this folder at all
    fn text(&self, start: &str) -> String {
        format!("say-so {} {} {} #{start}", self.version, self.build, self.system_version)
    }

    /// The number is empty in what a version before the first release wrote.
    fn read(text: &str) -> Option<(Origin, &str)> {
        // On Android, an earlier version of the app may have kept something else there
        let (text, start) = text.strip_prefix("say-so ")?.rsplit_once(" #").unwrap_or((&text[7..], ""));
        let mut parts = text.splitn(3, ' ').map(str::to_owned);
        let (version, build) = (parts.next()?, parts.next()?);
        Some((Origin { version, build, system_version: parts.next().unwrap_or_default() }, start))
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
    /// For a thread that outlives a call
    itself: Weak<SaySo>,
    server: String,
    about: About,
    origin: Origin,
    /// The number of this start. Never sent
    this: String,
    device: Device,
    platform: Arc<dyn Platform>,
    folder: PathBuf,
    counting: Kept<Counting>,
    reports: Kept<Reports>,
    /// Problems that the person described and hasn't agreed to send. Not in a file, where another window of the app, or the
    /// next start, would find them
    drafts: Mutex<Vec<Message>>,
    collected: Once,
    /// Whether the last two starts ended within seconds. Only then is it worth the time to find out why
    may_keep_failing: bool,
    /// The last start ended while it read the system's records, so that takes long or is what ends the app
    was_reading: bool,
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
        // Android keeps up to 128 bytes of `Self::origin`: 7 before the version, 32 for it, 32 for the build, 2 between, 10 for the start
        let system_version = device.version[..device.version.floor_char_boundary(45)].to_owned();
        let origin = Origin { version: version(&app.version), build: version(&app.build), system_version };
        // As long as Android has room for. It is told from the 32 that are kept, so one in 134 million would be taken for another
        let this = random::<4>();
        #[cfg(any(target_os = "android", target_os = "linux", windows))]
        if !device.notes_native_crashes {
            catch::install(&folder, origin.text(&this));
        }
        #[cfg(target_vendor = "apple")]
        let crashed_at = apple::take_mark(&folder);
        #[cfg(target_vendor = "apple")]
        apple::mark_crashes(&folder);

        let (counting, reports) =
            (Kept::<Counting>::new(folder.join("counting.json")), Kept::<Reports>::new(folder.join("reports.json")));
        // A new installation, or one that removed it for a no. Those of an earlier version of this crate have the file
        let is_new = !folder.join("reports.json").exists();
        let started_before = counting.change(|counting| std::mem::replace(&mut counting.started_before, true)).unwrap_or(false);
        let (short_starts, was_reading) = reports
            .change(|reports| {
                let at = now_exactly();
                if is_new {
                    reports.seen = at;
                }
                #[cfg(target_vendor = "apple")]
                crashed_at.into_iter().for_each(|at| reports.marked(at));
                let start = Start {
                    id: this.clone(),
                    at,
                    #[cfg(windows)]
                    process: catch::this_process(),
                    #[cfg(windows)]
                    origin: origin.text(&this),
                    ..Start::default()
                };
                (reports.begin(start), std::mem::take(&mut reports.is_reading))
            })
            .unwrap_or_default();
        let say_so = Arc::new_cyclic(|itself| SaySo {
            itself: itself.clone(),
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
            this,
            device,
            platform,
            folder,
            counting,
            reports,
            drafts: Mutex::default(),
            collected: Once::new(),
            may_keep_failing: short_starts >= 2,
            was_reading,
            started_before,
            task_finished: AtomicBool::new(false),
        });
        let started = say_so.clone();
        aside(move || {
            thread::sleep(Duration::from_millis(SHORT_START as u64));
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

    /// Whether to show the question now: after the first finished task, at the latest at the second start. Not while the file with
    /// the answer can't be read, as there may be one, and not again after a no that couldn't replace an old yes.
    pub fn should_ask_to_count(&self) -> bool {
        (self.started_before || self.task_finished.load(Ordering::Relaxed))
            && !self.counting.is_outdated()
            && self.counting.read_within(LONGEST_BLINK).is_ok_and(|counting| counting.allowed.is_none())
    }

    /// The person has done with the app what it is for.
    pub fn finished_a_task(&self) {
        self.task_finished.store(true, Ordering::Relaxed);
    }

    /// The person's answer, None before there is one and while it can't be read.
    pub fn counts(&self) -> Option<bool> {
        self.counting.read_within(LONGEST_BLINK).unwrap_or_default().allowed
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

    /// The person's choice, `Ask` before there is one and while it can't be read.
    pub fn reporting(&self) -> Reporting {
        self.reports.read_within(LONGEST_BLINK).unwrap_or_default().reporting
    }

    /// False as with [`Self::set_counts`].
    pub fn set_reporting(&self, reporting: Reporting) -> bool {
        match reporting {
            Reporting::Always => self.reports.change(|reports| reports.choose(reporting, &self.this)),
            Reporting::Ask | Reporting::Never => self.reports.withdraw(|reports| reports.choose(reporting, &self.this)),
        }
        .is_ok()
    }

    /// The newest crash that the person hasn't decided about. After "Always" only one from before that choice. The first call reads
    /// the system's records, which takes some milliseconds, so not on the thread for the screen.
    pub fn crash_to_ask_about(&self) -> Option<Report> {
        // In an app that is about to crash again, the first one found has to do
        let is_urgent = self.may_keep_failing && self.reports.read().keeps_failing();
        self.undecided().filter(|_| is_urgent).or_else(|| {
            self.collect();
            self.undecided()
        })
    }

    /// Call it before anything else loads. After two starts in a row that crashed within seconds, it is true if there is a crash to
    /// ask about: then ask at once, or the person never gets to answer. And it sends what needs no answer any more, and waits for
    /// that, as the app may be about to crash again. All this takes 3 seconds at most, and 0.1 if the last starts may have been
    /// short looks, unless the last one ended while it read the system's records.
    pub fn should_ask_first(&self) -> bool {
        let Some(itself) = self.itself.upgrade().filter(|_| self.may_keep_failing) else { return false };
        let start = Instant::now();
        let collecting = aside(move || itself.collect());
        // The crate's own notes come first, and with two of them the system's records don't matter
        while !self.reports.read().keeps_failing() {
            let longest = if self.was_reading || self.reports.read().has_failed() { LONGEST_WAIT } else { LONGEST_LOOK };
            if collecting.is_finished() && !self.reports.read().keeps_failing() || start.elapsed() >= longest {
                return false;
            }
            thread::sleep(A_MOMENT);
        }
        #[cfg(target_vendor = "apple")]
        wait_for(&|| self.reports.read().has_news(), start + LONGEST_FOR_METRICKIT);
        let sending = self.itself.upgrade().map(|itself| aside(move || itself.send_reports()));
        let asks = self.undecided().is_some();
        if !asks {
            wait_for(&|| sending.as_ref().is_none_or(JoinHandle::is_finished), start + LONGEST_WAIT);
        }
        asks
    }

    /// [`Self::submit_report`], for who doesn't tell the person what became of it.
    pub fn send_report(self: Arc<Self>, id: &str, note: Option<String>) {
        self.submit_report(id, note);
    }

    /// The person agreed to a report from [`Self::crash_to_ask_about`] or [`Self::describe_problem`].
    pub fn submit_report(self: Arc<Self>, id: &str, note: Option<String>) -> Submitted {
        let (draft, now) = (self.take_draft(id), now());
        let result = self.reports.change(|reports| match draft.clone() {
            Some(mut draft) => {
                draft.set_note(note.as_deref().unwrap_or_default());
                reports.add_problem(draft, now * 1000);
                true
            }
            None => {
                reports.forget_old(now);
                reports.approve(id, note.as_deref())
            }
        });
        match result {
            Ok(true) => {
                aside(move || self.send_reports());
                Submitted::Accepted
            }
            Ok(false) => Submitted::Gone,
            Err(_) => {
                self.drafts().extend(draft);
                Submitted::NotSaved
            }
        }
    }

    /// Holds as every no does: on a full disk, all that waits goes with it, and "Always" too.
    pub fn discard_report(&self, id: &str) {
        if self.take_draft(id).is_none() {
            let _ = self.reports.withdraw(|reports| reports.discard(id));
        }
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

    /// How many bytes are left for what the person writes. Below zero, the end of it is cut off and never sent, so say so while they
    /// can still shorten it.
    pub fn note_room(&self, note: &str) -> i64 {
        MOST_NOTE as i64 - note.trim().len() as i64
    }

    /// Notes an exception that nobody caught, for the next start. `source` is what noted it, such as `kotlin`.
    pub fn threw(&self, source: &str, errors: Vec<Thrown>) {
        let place = |function: Function| Place::named(&function.name, function.line);
        let errors =
            errors.into_iter().map(|error| Mistake { kind: error.name, stack: error.stack.into_iter().map(place).collect() });
        let crash = Crash { source: source.into(), kind: "exception", errors: errors.collect(), ..Default::default() };
        self.crashes_now(crash);
    }

    /// For the system to keep with its own record of a crash, at most 128 bytes.
    pub fn origin(&self) -> Vec<u8> {
        self.origin.text(&self.this).into_bytes()
    }
}

impl SaySo {
    fn undecided(&self) -> Option<Report> {
        let mut reports = self.reports.read();
        reports.forget_old(now());
        reports.undecided().map(shown)
    }

    /// What was thrown ends the app.
    fn crashes_now(&self, crash: Crash) {
        let at = now_exactly();
        let message = self.message(self.origin.clone(), at / 1000, crash);
        let _ = self.reports.change(|reports| {
            reports.crashed(&|start| start.id == self.this, at);
            reports.add(message, at, reports.reporting);
        });
    }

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
            #[cfg(any(target_os = "android", target_os = "linux", windows))]
            self.collect_notes();
            let recorded = self.platform.crashes(self.reports.read().seen).into_iter();
            let recorded: Vec<_> = recorded
                .map(|SystemCrash { at, origin, hang, record }| {
                    (at, String::from_utf8(origin).unwrap_or_default(), read(hang, &record))
                })
                .collect();
            let _ = self.reports.change(|reports| {
                reports.is_reading = false;
                let (seen, now) = (reports.seen, now_exactly());
                for (at, origin, crash) in recorded {
                    if at <= seen {
                        continue; // Another process of the app was faster
                    }
                    // If the clock was put back since, what crashes until it is that late again still counts
                    reports.seen = reports.seen.max(at.min(now));
                    #[cfg(windows)]
                    let origin = reports.origin_of(&origin).unwrap_or(origin); // Others stay unread, as they are no origin
                    // Without an origin it is from before the app had this crate, and nobody knows from which version
                    let Some((origin, id)) = Origin::read(&origin) else { continue };
                    let choice = match reports.crashed(&|start| start.id == id, at) {
                        Some(start) => start.choice,
                        None if id.is_empty() => Reporting::Ask,
                        // Known from a note, or from a build with another folder, or from before the person's choices were lost
                        None => continue,
                    };
                    if let Some(crash) = crash {
                        reports.add(self.message(origin, at / 1000, crash), at, choice);
                    }
                }
            });
        });
    }

    /// Before the system's records, as those may take long and the app may crash meanwhile. A note stays until its report is written
    /// down.
    #[cfg(any(target_os = "android", target_os = "linux", windows))]
    fn collect_notes(&self) {
        let (files, notes): (Vec<_>, Vec<_>) = catch::notes(&self.folder).into_iter().unzip();
        let result = self.reports.change(|reports| {
            reports.is_reading = true; // What comes next
            for note in notes.into_iter().flatten() {
                if let Some(choice) = reports.noted(&note.start, note.at) {
                    reports.add(self.message(note.origin, note.at / 1000, note.crash), note.at, choice);
                }
            }
        });
        if result.is_ok() {
            files.into_iter().for_each(|file| _ = fs::remove_file(file));
        }
    }

    fn message(&self, origin: Origin, at: i64, crash: Crash) -> Message {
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
            id: random::<16>(),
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
        let due = self.reports.change(|reports| reports.due(now)).unwrap_or_default();
        if due.is_empty() {
            return;
        }
        for message in due {
            if !self.reports.read().may_send(&message.id) {
                continue; // Taken back while the one before was on its way
            }
            let answer = self.post("report", message.text().into_bytes());
            let _ = self.reports.change(|reports| reports.answered(&message.id, now, &answer));
            if !matches!(answer, Answer::Done { .. } | Answer::Later) {
                break;
            }
        }
        let _ = self.reports.change(Reports::tried);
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
fn aside(work: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    thread::spawn(Box::new(work) as Box<dyn FnOnce() + Send>)
}

fn wait_for(is_done: &dyn Fn() -> bool, until: Instant) {
    while !is_done() && Instant::now() < until {
        thread::sleep(A_MOMENT);
    }
}

/// In hexadecimal digits, two for each of the bytes
fn random<const BYTES: usize>() -> String {
    let mut random = [0; BYTES];
    getrandom::fill(&mut random).expect("a system without random numbers");
    random.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn shown(message: &Message) -> Report {
    Report { id: message.id.clone(), text: pretty(&message.text()) }
}

fn is_name(text: &str) -> bool {
    (1..=40).contains(&text.len()) && text.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

/// In seconds since 1970
fn now() -> i64 {
    now_exactly() / 1000
}

/// In milliseconds since 1970
fn now_exactly() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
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

        fn crashes(&self, after: i64) -> Vec<SystemCrash> {
            self.crashes.iter().filter(|crash| crash.at > after).cloned().collect()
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

    /// For those that still send. One more is left, which `start` has waiting
    fn wait_for_threads(say_so: &Arc<SaySo>) {
        while Arc::strong_count(say_so) > 2 {
            thread::yield_now();
        }
    }

    /// What the app left behind the last time
    fn left_behind(name: &str, change: impl FnOnce(&mut Reports)) {
        fs::create_dir_all(folder(name)).unwrap();
        Kept::<Reports>::new(folder(name).join("reports.json")).change(change).unwrap();
    }

    fn started(id: &str, at: i64) -> Start {
        Start { id: id.into(), at, ..Default::default() }
    }

    /// The same of a start with this number
    fn hang_in(start: &str, at: i64) -> SystemCrash {
        SystemCrash { origin: format!("say-so 1.3.0 400 15 #{start}").into(), ..hang(at, "a") }
    }

    #[test]
    fn a_no_stops_what_has_not_gone_out() {
        let file = folder("no").join("reports.json");
        let meanwhile =
            Box::new(move || Kept::<Reports>::new(file.clone()).change(|reports| reports.choose(Reporting::Never, "")).unwrap());
        left_behind("no", |reports| {
            reports.reporting = Reporting::Always;
            ["1", "2"].iter().for_each(|id| _ = reports.begin(started(id, 0)));
        });
        let crashes = vec![
            hang_in("2", now_exactly()),
            SystemCrash { origin: b"say-so 1.3.0 400 15 #1".into(), ..hang(now_exactly() - 2000, "b") },
        ];
        let answer = Posted::Answered { status: 503, body: vec![] };
        let (say_so, fake) = start("no", Fake { meanwhile, answer, arrived: Default::default(), crashes });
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

    /// A link to itself stands for a file that is there but can't be read, for root too.
    #[cfg(unix)]
    #[test]
    fn nobody_is_asked_to_count_while_the_answer_cant_be_read() {
        let fake = Fake { meanwhile: Box::new(|| ()), answer: Posted::NotSent, arrived: Default::default(), crashes: vec![] };
        let (say_so, _) = start("unread-count", fake);
        say_so.finished_a_task();
        assert!(say_so.should_ask_to_count());

        let file = folder("unread-count").join("counting.json");
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&file, &file).unwrap();
        assert!(!say_so.should_ask_to_count());
        fs::remove_dir_all(folder("unread-count")).unwrap();
    }

    #[cfg(unix)] // Windows doesn't rename a folder in use
    #[test]
    fn nobody_is_asked_to_count_again_after_a_no_that_couldnt_be_written() {
        let fake = Fake { meanwhile: Box::new(|| ()), answer: Posted::NotSent, arrived: Default::default(), crashes: vec![] };
        let (say_so, _) = start("unwritten-no", fake);
        say_so.counting.change(|counting| counting.allow(true)).unwrap();
        say_so.finished_a_task();

        fs::rename(folder("unwritten-no"), folder("unwritten-no-away")).unwrap();
        assert!(!say_so.clone().set_counts(false));
        assert!(!say_so.should_ask_to_count());
        fs::rename(folder("unwritten-no-away"), folder("unwritten-no")).unwrap();
        assert!(!say_so.should_ask_to_count());
        assert!(say_so.clone().set_counts(false), "the second try is written");
        assert!(!say_so.should_ask_to_count());
        fs::remove_dir_all(folder("unwritten-no")).unwrap();
    }

    #[test]
    fn the_newest_crashes_stay_and_none_comes_twice() {
        left_behind("newest", |reports| (0..5).for_each(|id| _ = reports.begin(started(&id.to_string(), 0))));
        // Android 11 gives them in the wrong order if they are more than 24 days apart
        let mut crashes: Vec<_> = ["d", "a", "c", "b", "a"]
            .iter()
            .zip(0..)
            .map(|(name, ago)| SystemCrash {
                origin: format!("say-so 1.3.0 400 15 #{ago}").into(),
                ..hang(now_exactly() - ago * 1000, name)
            })
            .collect();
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
        let long = "é".repeat(2001);
        assert_eq!((say_so.note_room(&long[2..]), say_so.note_room(&long)), (0, -2));
        assert!(say_so.describe_problem(&long).unwrap().text.contains(&format!("\"{}\"", &long[2..])));
        let (other, _) = start("draft", fake());
        other.collect();
        say_so.discard_report(&third.id);
        // A folder in its place, so that it can't be written
        let new = folder("draft").join("reports.new");
        fs::create_dir(&new).unwrap();
        assert_eq!(say_so.clone().submit_report(&first.id, None), Submitted::NotSaved);
        fs::remove_dir(new).unwrap();
        say_so.send_reports();
        assert!(say_so.reports.read().waiting.is_empty());
        assert_eq!(say_so.clone().submit_report(&first.id, None), Submitted::Accepted);
        assert_eq!(say_so.clone().submit_report(&second.id, Some(String::new())), Submitted::Accepted);
        assert_eq!(say_so.clone().submit_report(&third.id, None), Submitted::Gone);
        let waiting = say_so.reports.read().waiting;
        let notes = waiting.iter().map(|waiting| (waiting.approved, waiting.message.note.as_deref().unwrap()));
        assert_eq!(notes.collect::<Vec<_>>(), [(true, "It is stuck"), (true, "It is slow")], "no more to say, but not less");
        wait_for_threads(&say_so);
        fs::remove_dir_all(folder("draft")).unwrap();
    }

    #[test]
    fn a_no_to_a_report_holds_on_a_full_disk() {
        let fake = |crashes| Fake {
            meanwhile: Box::new(|| ()),
            answer: Posted::Answered { status: 204, body: vec![] },
            arrived: Default::default(),
            crashes,
        };
        let (first, _) = start("full", fake(vec![]));
        // By a clock that is ahead, so that it isn't too old for the next start
        let crash = SystemCrash { origin: first.origin(), ..hang(now_exactly() + 1000, "a") };
        let (second, _) = start("full", fake(vec![crash.clone()]));
        let report = second.crash_to_ask_about().unwrap();
        // A folder in its place, so that it can't be written
        let new = folder("full").join("reports.new");
        fs::create_dir(&new).unwrap();
        second.discard_report(&report.id);
        fs::remove_dir(new).unwrap();
        assert!(second.crash_to_ask_about().is_none());
        assert!(second.set_reporting(Reporting::Always));
        thread::sleep(Duration::from_millis(1100));
        let (third, server) = start("full", fake(vec![crash]));
        assert!(third.crash_to_ask_about().is_none());
        third.send_reports();
        assert!(server.arrived.lock().unwrap().is_empty());
        fs::remove_dir_all(folder("full")).unwrap();
    }

    #[test]
    fn nobody_is_asked_about_what_is_too_old_to_send() {
        let fake = Fake { meanwhile: Box::new(|| ()), answer: Posted::NotSent, arrived: Default::default(), crashes: vec![] };
        let (say_so, _) = start("old", fake);
        let crash = || Crash { source: "panic-hook".into(), kind: "panic", ..Default::default() };
        let days_ago = |days: i64| now() - days * 24 * 60 * 60;
        for (days, is_shown) in [(30, false), (29, true)] {
            let message = say_so.message(say_so.origin.clone(), days_ago(days), crash());
            let id = message.id.clone();
            say_so.reports.change(|reports| reports.add(message, days_ago(days) * 1000, Reporting::Ask)).unwrap();
            assert_eq!(say_so.crash_to_ask_about().is_some(), is_shown);
            let submitted = say_so.clone().submit_report(&id, None);
            assert_eq!(submitted, if is_shown { Submitted::Accepted } else { Submitted::Gone });
        }
        wait_for_threads(&say_so);
        fs::remove_dir_all(folder("old")).unwrap();
    }

    #[test]
    fn what_needs_no_answer_goes_before_the_next_crash() {
        for (name, keeps_crashing) in [("loop", true), ("looks", false)] {
            let earlier = now_exactly() - 100_000;
            left_behind(name, |reports| {
                reports.reporting = Reporting::Always;
                reports.begin(started("1", earlier));
            });
            let fake = || Fake {
                meanwhile: Box::new(|| thread::sleep(Duration::from_millis(200))),
                answer: Posted::Answered { status: 204, body: vec![] },
                arrived: Default::default(),
                crashes: vec![hang_in("1", earlier + 1000)],
            };
            // The second start ends while it sends
            let (second, _) = start(name, fake());
            assert!(!second.should_ask_first());
            second.collect();
            assert_eq!(second.reports.change(|reports| reports.due(now())).unwrap().len(), 1);
            if keeps_crashing {
                second
                    .reports
                    .change(|reports| reports.crashed(&|start| start.id == second.this, now_exactly()).is_some())
                    .unwrap();
            }

            let (third, server) = start(name, fake());
            assert!(!third.should_ask_first());
            assert_eq!(server.arrived.lock().unwrap().len(), usize::from(keeps_crashing));
            assert_eq!(third.reports.read().waiting.is_empty(), keeps_crashing, "it waited for the answer");
            fs::remove_dir_all(folder(name)).unwrap();
        }
    }

    #[test]
    fn a_crash_counts_by_what_was_chosen_when_it_happened() {
        use Reporting::*;
        for (name, first, then, is_asked) in
            [("yes", Ask, Always, true), ("yes-after-no", Never, Always, false), ("ask-after-no", Never, Ask, false)]
        {
            left_behind(name, |reports| {
                reports.reporting = first;
                reports.begin(started("1", 0));
            });
            let fake = |crashes| Fake {
                meanwhile: Box::new(|| ()),
                answer: Posted::Answered { status: 204, body: vec![] },
                arrived: Default::default(),
                crashes,
            };
            let (second, server) = start(name, fake(vec![]));
            second.collect();
            assert!(second.set_reporting(then));
            // It only becomes known later, and by the clock it is from after the choice
            thread::sleep(Duration::from_millis(2));
            let (third, _) = start(name, fake(vec![hang_in("1", now_exactly())]));
            assert_eq!(third.crash_to_ask_about().is_some(), is_asked);
            second.send_reports();
            assert!(server.arrived.lock().unwrap().is_empty());
            fs::remove_dir_all(folder(name)).unwrap();
        }
    }

    #[test]
    fn a_record_from_the_future_hides_no_other() {
        left_behind("future", |reports| {
            ["1", "2"].iter().for_each(|id| _ = reports.begin(started(id, 0)));
        });
        let fake = |crashes| Fake { meanwhile: Box::new(|| ()), answer: Posted::NotSent, arrived: Default::default(), crashes };
        let ahead = hang_in("1", now_exactly() + 3_600_000);
        let (first, _) = start("future", fake(vec![ahead.clone()]));
        first.collect();
        thread::sleep(Duration::from_millis(2));
        // And the clock was put back while the second one ran
        left_behind("future", |reports| reports.seen = now_exactly() + 3_600_000);
        let (second, _) = start("future", fake(vec![ahead, hang_in("2", now_exactly() - 2000)]));
        second.collect();
        assert_eq!(second.reports.read().waiting[0].message.times, 2, "each once");
        fs::remove_dir_all(folder("future")).unwrap();
    }

    #[test]
    fn two_builds_with_their_own_folders_dont_see_each_others_crashes() {
        let fake = |crashes| Fake { meanwhile: Box::new(|| ()), answer: Posted::NotSent, arrived: Default::default(), crashes };
        let (test, _) = start("for-tests", fake(vec![]));
        let crash = SystemCrash { origin: test.origin(), ..hang(now_exactly() + 60_000, "a") };
        let (real, _) = start("real", fake(vec![crash.clone()]));
        assert!(real.crash_to_ask_about().is_none());
        let (test, _) = start("for-tests", fake(vec![crash]));
        assert!(test.crash_to_ask_about().unwrap().text.contains("\"system_version\": \"16\""));
        for name in ["for-tests", "real"] {
            fs::remove_dir_all(folder(name)).unwrap();
        }
    }

    /// Its system takes 400 ms to tell of crashes
    struct Slow(Fake);

    impl Platform for Slow {
        fn device(&self) -> Device {
            self.0.device()
        }

        fn post(&self, url: String, body: Vec<u8>) -> Posted {
            self.0.post(url, body)
        }

        fn crashes(&self, after: i64) -> Vec<SystemCrash> {
            thread::sleep(Duration::from_millis(400));
            self.0.crashes(after)
        }
    }

    fn start_slowly(name: &str, crashes: Vec<SystemCrash>) -> Arc<SaySo> {
        let app = App { server: "https://x".into(), name: "example".into(), version: "1".into(), build: "1".into() };
        let fake = Fake { meanwhile: Box::new(|| ()), answer: Posted::NotSent, arrived: Default::default(), crashes };
        SaySo::start(app, folder(name).to_str().unwrap().into(), Arc::new(Slow(fake)))
    }

    #[test]
    fn slow_records_of_the_system_hold_up_nobody_who_only_looked() {
        let begin = |reports: &mut Reports| {
            ["1", "2"].iter().for_each(|id| _ = reports.begin(started(id, now_exactly() - 1000)));
        };
        left_behind("slow", begin);
        let looked = start_slowly("slow", vec![]);
        let start = Instant::now();
        assert!(!looked.should_ask_first());
        assert!(start.elapsed() < Duration::from_millis(300));
        looked.collect(); // Waits for the thread that still does
        // Nor after starts that didn't even begin to read them
        for _ in ["third", "fourth"] {
            start_slowly("slow", vec![]);
        }
        let start = Instant::now();
        assert!(!start_slowly("slow", vec![]).should_ask_first());
        assert!(start.elapsed() < Duration::from_millis(300));
        // Nor does changing the settings wait for them
        let start = Instant::now();
        assert!(start_slowly("slow", vec![]).set_reporting(Reporting::Never));
        assert!(start.elapsed() < Duration::from_millis(300));
        fs::remove_dir_all(folder("slow")).unwrap();

        // The app crashed before they were read, so the next time it waits
        left_behind("slow-loop", begin);
        let crashes = ["1", "2"].map(|id| hang_in(id, now_exactly() - 500));
        left_behind("slow-loop", |reports| reports.is_reading = true);
        let looped = start_slowly("slow-loop", crashes.into());
        assert!(looped.should_ask_first());
        wait_for_threads(&looped);
        fs::remove_dir_all(folder("slow-loop")).unwrap();
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn a_note_counts_before_the_slow_records_do() {
        left_behind("notes", |reports| {
            ["1", "2"].iter().for_each(|id| _ = reports.begin(started(id, now_exactly() - 1000)));
        });
        for id in ["1", "2"] {
            let note = format!("say-so 1.3.0 400 15 #{id}\n{}\npanic-hook panic\n-\n", now_exactly() - 500);
            fs::write(folder("notes").join(format!("crash-{id}")), note).unwrap();
        }
        // Nor does one go that can't be read
        fs::create_dir(folder("notes").join("crash-3")).unwrap();
        let say_so = start_slowly("notes", vec![]);
        // As long as it can't be written down, the note stays
        let new = folder("notes").join("reports.new");
        fs::create_dir(&new).unwrap();
        say_so.collect_notes();
        assert!(folder("notes").join("crash-2").exists());
        fs::remove_dir(new).unwrap();
        let start = Instant::now();
        assert!(say_so.should_ask_first());
        assert!(say_so.crash_to_ask_about().is_some());
        assert!(start.elapsed() < Duration::from_millis(300));
        assert!(say_so.reports.read().is_reading);
        say_so.collect();
        assert!(!say_so.reports.read().is_reading);
        assert!(!folder("notes").join("crash-2").exists());
        assert!(crate::catch::notes(&folder("notes")).is_empty());
        wait_for_threads(&say_so);
        fs::remove_dir_all(folder("notes")).unwrap();
    }

    #[test]
    fn what_an_earlier_version_left_is_not_lost() {
        // Of version 0.1.0 before its release, which hadn't seen a crash yet
        fs::create_dir_all(folder("update")).unwrap();
        fs::write(
            folder("update").join("reports.json"),
            r#"{"reporting":"Ask","seen":0,"short_starts":0,"waiting":[],"tried_at":null,"stopped_at":null}"#,
        )
        .unwrap();
        let crashes = vec![hang(now() * 1000 - 30_000, "a")];
        let fake = Fake { meanwhile: Box::new(|| ()), answer: Posted::NotSent, arrived: Default::default(), crashes };
        let (say_so, _) = start("update", fake);
        #[cfg(any(target_os = "linux", windows))]
        {
            let seconds = now() - 20;
            fs::write(folder("update").join("crash-1"), format!("say-so 1.3.0 400 15\n{seconds}\npanic-hook panic\n-\n"))
                .unwrap();
        }
        say_so.collect();
        let kinds: Vec<_> = say_so.reports.read().waiting.into_iter().map(|waiting| waiting.message.kind).collect();
        assert_eq!(kinds, if cfg!(target_vendor = "apple") { vec!["hang"] } else { vec!["hang", "panic"] });
        assert!(say_so.crash_to_ask_about().is_some());
        fs::remove_dir_all(folder("update")).unwrap();
    }

    #[test]
    fn what_the_system_knows_from_before_the_first_start_is_left_alone() {
        let crashes = vec![hang(now() * 1000 - 1000, "a")];
        let fake = Fake { meanwhile: Box::new(|| ()), answer: Posted::NotSent, arrived: Default::default(), crashes };
        let (say_so, _) = start("cleared", fake);
        assert!(say_so.crash_to_ask_about().is_none());
        fs::remove_dir_all(folder("cleared")).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn the_log_adds_what_nobody_noted() {
        let now = now() * 1000 + 60_000; // Later than the first start
        let logged = |at, function, process: &str| SystemCrash { origin: process.into(), ..hang(at, function) };
        // The first start's crash, that of the second, which has a note, and that of somebody else
        let crashes = vec![logged(now - 1000, "a", "1-a"), logged(now + 500, "b", "2-b"), logged(now + 600, "c", "3-c")];
        let fake = Fake { meanwhile: Box::new(|| ()), answer: Posted::NotSent, arrived: Default::default(), crashes };
        let (say_so, _) = start("log", fake);
        for process in ["1-a", "2-b"] {
            let start = Start {
                id: process.into(),
                process: process.into(),
                origin: format!("say-so 1.2.0 300 10 #{process}"),
                ..Default::default()
            };
            say_so.reports.change(|reports| reports.begin(start)).unwrap();
        }
        let note = format!("say-so 1.2.0 300 10 #2-b\n{now}\npanic-hook panic\n-\n");
        fs::write(folder("log").join("crash-2-b"), note).unwrap();
        say_so.collect();
        let waiting = say_so.reports.read().waiting;
        assert_eq!(waiting.iter().map(|waiting| waiting.message.kind.as_str()).collect::<Vec<_>>(), ["hang", "panic"]);
        assert!(waiting[0].message.details.contains(r#""version":"1.2.0""#));
        fs::remove_dir_all(folder("log")).unwrap();
    }

    #[test]
    fn an_origin_fits_and_is_told_from_other_texts() {
        let longest = Origin { version: "v".repeat(32), build: "b".repeat(32), system_version: "s".repeat(45) };
        let text = longest.text("0123abcd");
        assert_eq!((text.len(), Origin::read(&text)), (128, Some((longest, "0123abcd"))));
        assert_eq!(Origin::read("say-so 1.3.0 400 15").unwrap().1, "");
        assert_eq!(Origin::read("what another library kept"), None);
    }
}
