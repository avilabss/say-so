//! What happens to a report after it came in: it gets names, joins its problem, and goes on to GlitchTip.
use crate::glitchtip::{GlitchTip, Trouble, event};
use crate::messages::{DAY, Report};
use crate::names::{look_up, nameless_problem, problem};
use crate::receive::Receiver;
use crate::symbols::Symbols;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{error::Error, sync::Arc, time::SystemTime};
use time::{Date, Duration};

/// Symbols belong on the server before a release is out. This leaves a week for those that were forgotten, and then a crash that
/// really was outside of our code is passed on as it is
const WAIT_FOR_SYMBOLS: Duration = Duration::days(7);

pub struct Work {
    receiver: Arc<Receiver>,
    symbols: Arc<Symbols>,
    /// Counts the uploads, as each can give waiting reports their names
    uploads: Arc<AtomicU64>,
    glitchtip: Option<GlitchTip>,
    looked_at: LookedAt,
}

/// Reports without names are only looked at again when something changed
#[derive(PartialEq, Clone, Copy)]
struct LookedAt {
    row: i64,
    uploads: u64,
    day: Date,
}

impl Work {
    pub fn new(receiver: Arc<Receiver>, symbols: Arc<Symbols>, uploads: Arc<AtomicU64>, glitchtip: Option<GlitchTip>) -> Work {
        Work { receiver, symbols, uploads, glitchtip, looked_at: LookedAt { row: 0, uploads: 0, day: Date::MIN } }
    }

    pub fn round(&mut self, today: Date) -> Result<(), Box<dyn Error>> {
        self.name(today)?;
        self.pass_on()
    }

    /// Looks again at all that wait once a day, as their week may be over, and after each upload. Otherwise only at new ones.
    fn name(&mut self, today: Date) -> Result<(), Box<dyn Error>> {
        let uploads = self.uploads.load(Ordering::Acquire);
        if today != self.looked_at.day {
            self.symbols.forget_unused(SystemTime::now())?;
        }
        if (uploads, today) != (self.looked_at.uploads, self.looked_at.day) {
            self.looked_at = LookedAt { row: 0, uploads, day: today };
        }
        loop {
            let waiting = self.receiver.store().waiting(self.looked_at.row)?;
            if waiting.is_empty() {
                return Ok(());
            }
            for (row, kept) in waiting {
                let report: Report = serde_json::from_str(&kept.body)?;
                let named = look_up(&self.symbols, &report);
                let waited = today - Date::parse(&kept.day, DAY)? >= WAIT_FOR_SYMBOLS;
                let found = problem(&report, &named).or_else(|| waited.then(|| nameless_problem(&report, &named)));
                if let Some(problem) = found {
                    self.receiver.store().found(&kept.id, &problem, &serde_json::to_string(&named)?)?;
                }
                self.looked_at.row = row;
            }
        }
    }

    fn pass_on(&self) -> Result<(), Box<dyn Error>> {
        let Some(glitchtip) = &self.glitchtip else { return Ok(()) };
        loop {
            let _alone = self.receiver.delivery();
            let Some(ready) = self.receiver.store().to_pass_on()? else { return Ok(()) };
            let title = self.receiver.store().problem(&ready.problem)?.map_or(String::new(), |problem| problem.title);
            let event = event(
                &serde_json::from_str(&ready.body)?,
                &serde_json::from_str::<Vec<_>>(&ready.named)?,
                &ready.problem,
                &title,
            );
            match glitchtip.send(&event) {
                Ok(()) => {}
                Err(Trouble::Down(why)) => return Err(format!("GlitchTip: {why}").into()),
                // It stays on the dashboard, and must not hold up the others
                Err(Trouble::Refused(why)) => eprintln!("GlitchTip refused report {}: {why}", ready.id),
            }
            self.receiver.store().passed_on(&ready.id)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Kept, MOST_REPORT_BYTES, Store};
    use std::io::{Read, Write};
    use std::{net::TcpListener, path::Path, thread};
    use time::macros::date;

    const TODAY: Date = date!(2026 - 12 - 28);
    /// Of the sample
    const ID: &str = "030c1e3a9b7d4c2f8a6e0d1b3c5f7a9e";

    fn number(receiver: &Receiver, sql: &str) -> i64 {
        receiver.store().db.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    /// One report of Kotlin, with names as in fixtures/mapping.txt
    fn trial() -> (tempfile::TempDir, Arc<Receiver>, Work) {
        let folder = tempfile::tempdir().unwrap();
        let receiver = Receiver::new(Store::in_memory(), || TODAY);
        receiver.announce("example", "1.4.0", &[], None).unwrap();
        let body = include_bytes!("../../messages/v1/report/accepted/kotlin-exception.json");
        receiver.store().report(&Report::read(body).ok().unwrap().message, "2026-12-28").unwrap();
        let symbols = Arc::new(Symbols::open(folder.path().into()).unwrap());
        let work = Work::new(receiver.clone(), symbols, Default::default(), None);
        (folder, receiver, work)
    }

    #[test]
    fn a_report_gets_its_names_when_the_symbols_come() {
        let (_folder, receiver, mut work) = trial();
        work.round(TODAY).unwrap();
        assert_eq!(number(&receiver, "select count(*) from reports where named is null"), 1);
        work.symbols.add(Path::new("fixtures/mapping.txt"), "example", "1.4.0", "412").unwrap();
        work.uploads.fetch_add(1, Ordering::Release);
        work.round(TODAY).unwrap();
        work.round(TODAY).unwrap();
        assert_eq!(
            number(&receiver, "select n from problems where named and title = 'exception in example.MainActivity.opens'"),
            1
        );
    }

    #[test]
    fn without_symbols_it_goes_on_after_a_week_and_stays_private() {
        let (_folder, receiver, mut work) = trial();
        work.round(TODAY + Duration::days(6)).unwrap();
        assert_eq!(number(&receiver, "select count(*) from problems"), 0);
        work.round(TODAY + Duration::days(7)).unwrap();
        assert_eq!(number(&receiver, "select count(*) from problems where not named"), 1);
        assert!(receiver.store().without_issue("example", "me/example", 10).unwrap().is_empty());
    }

    #[test]
    fn a_deleted_report_reaches_nobody_afterwards_and_doesnt_come_back() {
        let (_folder, receiver, mut work) = trial();
        // While it is on its way to a slow GlitchTip, someone wants it deleted
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://key@{}/1", listener.local_addr().unwrap());
        work.glitchtip = Some(GlitchTip::new(ureq::agent(), &address).ok().unwrap());
        let has_arrived = Arc::new(AtomicU64::new(0));
        let (theirs, arrived) = (receiver.clone(), has_arrived.clone());
        let glitchtip = thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            let deleting = thread::spawn({
                let arrived = arrived.clone();
                move || (theirs.forget(ID).unwrap(), arrived.load(Ordering::SeqCst))
            });
            stream.set_read_timeout(Some(std::time::Duration::from_millis(200))).unwrap();
            while stream.read(&mut [0; 4096]).is_ok_and(|len| len > 0) {}
            arrived.store(1, Ordering::SeqCst);
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            deleting.join().unwrap()
        });
        work.round(TODAY + Duration::days(8)).unwrap();
        // Deleting waited for it, so that whoever does it finds it in GlitchTip too
        assert_eq!(glitchtip.join().unwrap(), (true, 1));

        // The app didn't hear that it had arrived, and sends it again
        let body = include_bytes!("../../messages/v1/report/accepted/kotlin-exception.json");
        let again = Report::read(body).ok().unwrap().message;
        assert_eq!(receiver.store().report(&again, "2026-12-29").unwrap(), Kept::Yes);
        assert_eq!(number(&receiver, "select count(*) from reports"), 0);
    }

    #[test]
    fn a_report_after_a_deleted_one_is_new() {
        let (_folder, receiver, mut work) = trial();
        work.round(TODAY).unwrap();
        let add = "insert into reports(id, day, app, version, kind, body)
                   select ?, day, app, version, kind, body from reports limit 1";
        receiver.store().db.execute(add, ["5"]).unwrap();
        work.round(TODAY).unwrap();
        let looked_at = work.looked_at.row;
        assert!(receiver.forget("5").unwrap());
        receiver.store().db.execute(add, ["6"]).unwrap();
        work.round(TODAY).unwrap();
        assert!(work.looked_at.row > looked_at);
    }

    #[test]
    fn names_wait_while_there_is_no_room_for_them() {
        let (_folder, receiver, mut work) = trial();
        let before = std::mem::replace(&mut receiver.store().report_bytes, MOST_REPORT_BYTES);
        work.round(TODAY + Duration::days(7)).unwrap();
        assert_eq!(number(&receiver, "select count(*) from reports where named is null"), 1);
        receiver.store().report_bytes = before;
        work.round(TODAY + Duration::days(8)).unwrap();
        assert_eq!(number(&receiver, "select count(*) from reports where named is null"), 0);
    }

    #[test]
    fn a_problem_goes_with_its_last_report_unless_it_has_an_issue() {
        for (issue, left) in [(false, 0), (true, 1)] {
            let (_folder, receiver, mut work) = trial();
            work.round(TODAY + Duration::days(7)).unwrap();
            let mut store = receiver.store();
            let id: String = store.db.query_row("select id from problems", [], |row| row.get(0)).unwrap();
            if issue {
                store.issue_opened("me/example", &id, "example", 1, "", "2026-12-28", 0).unwrap();
            }
            assert!(store.forget(ID, "2026-12-28").unwrap());
            drop(store);
            assert_eq!(number(&receiver, "select count(*) from reports"), 0);
            assert_eq!(number(&receiver, "select count(*) from problems"), left);
        }
    }
}
