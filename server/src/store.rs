//! Everything that is kept: sums of the counts, and reports until they are 90 days old. No message of a count is ever stored.
use crate::messages::{Count, First, Report};
use rusqlite::{Connection, OptionalExtension, Result, ffi, params};
use std::path::Path;

/// Long enough to see whether a new version solved a problem. GlitchTip has the same in compose.yml, and backups keep them for longer
const KEEP_REPORTS_DAYS: i64 = 90;
/// Keeps invented reports from filling the disk of a small server. At 6 KB each, 4 of them names, that is 350,000
pub const MOST_REPORT_BYTES: i64 = 2 << 30;
/// Invented system versions could make a new row each. Beyond this many a day they are left out. Eight apps with four versions on
/// six systems of ten versions each make 1,920
const MOST_ROWS_A_DAY: i64 = 50_000;
/// An app sends a report again until it hears that it arrived, for 30 days after the crash. One more, as days begin elsewhere
const REMEMBER_DELETED_DAYS: i64 = 31;

/// `again` keeps messages that may be doubles apart, so that a sum can be shown with and without them.
const TABLES: &str = "
create table if not exists apps(app text primary key) without rowid;
create table if not exists versions(
    app text, version text, announced integer not null, -- seconds since 1970
    primary key(app, version)) without rowid;
create table if not exists features(app text, feature text, primary key(app, feature)) without rowid;
create table if not exists users(
    day text, app text, version text, system text, system_version text, again integer,
    n integer not null, week integer not null, month integer not null, ever integer not null,
    told integer not null, -- how many of n said which features were used
    odd integer not null, -- how many of n named something unknown
    primary key(day, app, version, system, system_version, again)) without rowid;
create table if not exists uses(
    day text, app text, version text, system text, feature text, step text, n integer not null,
    primary key(day, app, version, system, feature, step)) without rowid;
create table if not exists oddities(
    day text, app text, message text, what text, n integer not null, primary key(day, app, message, what)) without rowid;
create table if not exists networks(
    day text, app text, largest integer not null, total integer not null, primary key(day, app)) without rowid;
create table if not exists reports(
    row integer primary key autoincrement, -- never used twice, so that the work after it can tell what is new
    id text not null unique, day text not null, app text not null, version text not null, kind text not null, body text not null,
    named text, -- its errors with names, null while it waits for symbols
    problem text,
    passed_on integer not null default 0, -- to GlitchTip
    -- Names it in its public issue. Random, as nobody may learn or guess the id from it. 8 bytes: among
    -- the 350,000 reports that fit in here, two alike have a chance of one in 300 million
    mark text not null default (lower(hex(randomblob(8))))
);
create index if not exists reports_by_day on reports(day);
create index if not exists reports_by_problem on reports(problem);
create index if not exists reports_waiting on reports(day) where named is null;
create index if not exists reports_to_pass_on on reports(day) where passed_on = 0;
create unique index if not exists reports_by_mark on reports(mark);
create table if not exists deleted(id text primary key, day text not null) without rowid; -- because someone asked for it
create table if not exists problems(
    id text primary key, app text not null, kind text not null, title text not null,
    named integer not null, -- 0 if it has a sender's words in it, which must not become public
    stack text not null, stack_version text not null,
    first text not null, last text not null, n integer not null, notes integer not null) without rowid;
create table if not exists reported(
    problem text, version text, system text, n integer not null, primary key(problem, version, system)) without rowid;
-- By GitHub's own ID, as one that is deleted and made anew has the same name, and its issues begin at 1 again
create table if not exists repositories(id integer primary key, name text not null unique collate nocase); -- owner/name, in any spelling
-- Each one that we opened, also if nobody knows any more what it is about, as it counts for its day
create table if not exists issues(
    repository integer, number integer,
    app text, -- null if its text doesn't tell
    about text, -- a problem's id, or 'written ' and the mark of a report that a person wrote. Null as above
    certain integer not null, -- 0 if only its text tells what it is about, which people can edit
    opened text not null, body text not null,
    written integer not null, -- when, in seconds since 1970, as is the next
    closed integer, -- null while it is open
    settled integer not null, -- closed as not planned or as a double, so it stays closed
    primary key(repository, number)) without rowid;
create index if not exists issues_by_about on issues(about);
create index if not exists issues_by_day on issues(opened);
-- Those that lead to what they are about, in repositories that are still there. A report has one issue, and a problem one in each
-- repository. If the texts of two name the same, someone copied it, and nobody knows which of them it is. One that names what
-- another app has is a copy for certain
create view if not exists known_issues as
    select name as repository, repository as repository_id, number, app, about, opened, body, written, closed, settled
    from issues join repositories on id = repository
    where about is not null and (certain or not exists(
        select 1 from issues as other where other.about = issues.about and other.app = issues.app
        and (other.repository <> issues.repository and issues.about like 'written %'
            or other.repository = issues.repository and other.number <> issues.number))
        and not exists(select 1 from problems where problems.id = about and problems.app <> issues.app)
        and not exists(select 1 from reports where about like 'written %' and mark = substr(about, 9) and reports.app <> issues.app));
";

/// Goes up with each change of tables that a database may have already
const VERSION: i64 = 1;
/// From 0, before the tables are made. The issues about problems are read from GitHub again. Those about what people wrote were in a
/// private repository then, which isn't read any more
const BEFORE_1: &str = "
alter table reports rename to old_reports;
drop index reports_by_day; drop index reports_by_problem; drop index reports_waiting; drop index reports_to_pass_on;
drop table issues;
";
/// And after. SQLite can't add a column whose default is random, so the reports are copied, and each gets its mark
const AFTER_1: &str = "
insert into reports(row, id, day, app, version, kind, body, named, problem, passed_on)
    select row, id, day, app, version, kind, body, named, problem, passed_on from old_reports;
drop table old_reports;
";

/// For counts of a version that nobody announced. No release may have this name
pub const OTHER: &str = "other";

/// What the server couldn't use, or doubts. For `app`, "" is one it doesn't know: its name is never stored.
#[derive(Debug, Clone, Copy)]
pub enum Oddity {
    UnknownApp,
    UnknownFeature,
    UnknownField,
    UnknownVersion,
    TooNew,
    Refused,
    Limited,
}

impl Oddity {
    fn text(self) -> &'static str {
        match self {
            Oddity::UnknownApp => "unknown app",
            Oddity::UnknownFeature => "unknown feature",
            Oddity::UnknownField => "unknown field",
            Oddity::UnknownVersion => "unknown version",
            Oddity::TooNew => "newer than this server",
            Oddity::Refused => "refused",
            Oddity::Limited => "over the limit",
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Kept {
    Yes,
    /// The app or its version isn't known here yet
    Unknown,
    Full,
}

pub struct Store {
    pub db: Connection,
    pub report_bytes: i64,
}

impl Store {
    pub fn open(file: &Path) -> Result<Store> {
        Self::ready(Connection::open(file)?)
    }

    #[cfg(test)]
    pub fn in_memory() -> Store {
        Self::ready(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn ready(db: Connection) -> Result<Store> {
        // With a write-ahead log, "normal" can lose the last moment in a power cut but never harms the file
        db.execute_batch("pragma journal_mode = wal; pragma synchronous = normal;")?;
        // Overwrites what is deleted, as people were promised that it is gone. The log is used again from its start, and the limit
        // cuts off what is left behind that
        db.execute_batch("pragma secure_delete = on; pragma journal_size_limit = 0;")?;
        let version: i64 = db.query_row("pragma user_version", [], |row| row.get(0))?;
        if version > VERSION {
            let why = "say-so.db was made by a newer version of this server".into();
            return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_CANTOPEN), Some(why)));
        }
        let is_old = version == 0 && db.table_exists(None, "reports")?; // A new one says 0 too
        if is_old {
            db.execute_batch("vacuum")?; // Version 0 didn't overwrite
        }
        let tx = db.unchecked_transaction()?;
        if is_old {
            tx.execute_batch(BEFORE_1)?;
        }
        tx.execute_batch(TABLES)?;
        if is_old {
            tx.execute_batch(AFTER_1)?;
        }
        tx.pragma_update(None, "user_version", VERSION)?;
        tx.commit()?;
        db.set_prepared_statement_cache_capacity(64); // Usually 16, and there are more statements than that below
        let report_bytes = report_bytes(&db)?;
        Ok(Store { db, report_bytes })
    }

    /// Makes an app's version known, and adds to its features. They stay known, as older versions go on naming them.
    pub fn announce(&mut self, app: &str, version: &str, features: &[String], now: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("insert or ignore into apps values(?)", [app])?;
        tx.execute("insert or ignore into versions values(?, ?, ?)", params![app, version, now])?;
        for feature in features {
            tx.execute("insert or ignore into features values(?, ?)", [app, feature])?;
        }
        tx.commit()
    }

    /// Adds a message to the sums of `day`. False if the app is unknown.
    pub fn count(&mut self, count: &Count, unknown_fields: bool) -> Result<bool> {
        if !known_app(&self.db, &count.app)? {
            self.odd(&count.day, "", "count", Oddity::UnknownApp)?;
            return Ok(false);
        }
        let tx = self.db.transaction()?;
        let Count { app, system, day, .. } = count;
        let mut oddities = vec![];
        if unknown_fields {
            oddities.push(Oddity::UnknownField);
        }
        let version = if known_version(&tx, app, &count.version)? {
            &count.version
        } else {
            oddities.push(Oddity::UnknownVersion);
            OTHER
        };
        let mut known = tx.prepare_cached("select 1 from features where app = ? and feature = ?")?;
        let mut add = tx.prepare_cached("insert into uses values(?, ?, ?, ?, ?, ?, 1) on conflict do update set n = n + 1")?;
        let mut unknown_feature = false;
        for (feature, step) in count.used.iter().flatten() {
            if known.exists([app, feature])? {
                add.execute([day, app, version, system, feature, step.text()])?;
            } else {
                unknown_feature = true;
            }
        }
        if unknown_feature {
            oddities.push(Oddity::UnknownFeature);
        }
        for what in &oddities {
            odd(&tx, day, app, "count", *what)?;
        }

        let mut system_version = count.system_version.as_deref().unwrap_or("");
        let mut row = tx.prepare_cached(
            "select 1 from users where day = ? and app = ? and version = ? and system = ? and system_version = ? and again = ?",
        )?;
        if !row.exists(params![day, app, version, system, system_version, count.again.is_some()])? {
            let rows: i64 = tx.prepare_cached("select count(*) from users where day = ?")?.query_row([day], |row| row.get(0))?;
            if rows >= MOST_ROWS_A_DAY {
                system_version = "";
            }
        }
        drop((row, known, add)); // They borrow what is committed below
        let first = |flag| count.first.contains(&flag) as i64;
        tx.prepare_cached(
            "insert into users values(?, ?, ?, ?, ?, ?, 1, ?, ?, ?, ?, ?) on conflict do update set n = n + 1,
             week = week + excluded.week, month = month + excluded.month, ever = ever + excluded.ever, told = told + excluded.told,
             odd = odd + excluded.odd",
        )?
        .execute(params![
            day,
            app,
            version,
            system,
            system_version,
            count.again.is_some(),
            first(First::Week),
            first(First::Month),
            first(First::Ever),
            count.used.is_some(),
            !oddities.is_empty(),
        ])?;
        tx.commit()?;
        Ok(true)
    }

    /// Keeps a report. One that is here already is a resend, and as good as kept.
    pub fn report(&mut self, report: &Report, today: &str) -> Result<Kept> {
        let Report { id, app, version, kind, .. } = report;
        if !known_app(&self.db, app)? {
            self.odd(today, "", "report", Oddity::UnknownApp)?;
            return Ok(Kept::Unknown);
        }
        if !known_version(&self.db, app, version)? {
            self.odd(today, app, "report", Oddity::UnknownVersion)?;
            return Ok(Kept::Unknown);
        }
        if self.report_bytes > MOST_REPORT_BYTES {
            return Ok(Kept::Full);
        }
        if self.db.prepare_cached("select 1 from deleted where id = ?")?.exists([id])? {
            return Ok(Kept::Yes); // As far as the app is concerned
        }
        let body = serde_json::to_string(report).expect("a report is plain data");
        let mut add = self
            .db
            .prepare_cached("insert or ignore into reports(id, day, app, version, kind, body) values(?, ?, ?, ?, ?, ?)")?;
        if add.execute([id, today, app, version, kind, &body])? > 0 {
            self.report_bytes += body.len() as i64;
        }
        Ok(Kept::Yes)
    }

    /// `message` is `count` or `report`.
    pub fn odd(&self, day: &str, app: &str, message: &str, what: Oddity) -> Result<()> {
        let app = if known_app(&self.db, app)? { app } else { "" };
        odd(&self.db, day, app, message, what)
    }

    /// Adds to how much of a day came from the busiest network. That is known only as long as the server runs, so after a restart
    /// `largest` is the least it can be.
    pub fn networks(&self, day: &str, app: &str, largest: u32, more: u32) -> Result<()> {
        self.db
            .prepare_cached(
                "insert into networks values(?, ?, ?, ?) on conflict do update set
                 largest = max(largest, excluded.largest), total = total + excluded.total",
            )?
            .execute(params![day, app, largest, more])?;
        Ok(())
    }

    pub fn forget_old_reports(&mut self, today: &str) -> Result<()> {
        let oldest = format!("-{KEEP_REPORTS_DAYS} days");
        if self.db.execute("delete from reports where day <= date(?, ?)", [today, &oldest])? > 0 {
            self.forgotten()?;
        }
        let oldest = format!("-{REMEMBER_DELETED_DAYS} days");
        self.db.execute("delete from deleted where day < date(?, ?)", [today, &oldest])?;
        Ok(())
    }

    /// Someone asked for it, by the number that the app showed. Also holds if it only arrives later. False if it isn't here.
    pub fn forget(&mut self, id: &str, today: &str) -> Result<bool> {
        self.db.execute("insert or replace into deleted values(?, ?)", [id, today])?;
        let was_here = self.db.execute("delete from reports where id = ?", [id])? > 0;
        if was_here {
            self.forgotten()?;
        }
        Ok(was_here)
    }

    /// A problem with an issue stays, to know it again. Any other goes with its last report.
    fn forgotten(&mut self) -> Result<()> {
        self.db.execute_batch(
            "delete from problems where not exists(select 1 from reports where problem = problems.id)
             and not exists(select 1 from issues where about = problems.id and issues.app = problems.app);
             delete from reported where problem not in (select id from problems);",
        )?;
        self.report_bytes = report_bytes(&self.db)?;
        Ok(())
    }
}

fn report_bytes(db: &Connection) -> Result<i64> {
    db.query_row("select coalesce(sum(octet_length(body) + coalesce(octet_length(named), 0)), 0) from reports", [], |row| {
        row.get(0)
    })
}

fn odd(db: &Connection, day: &str, app: &str, message: &str, what: Oddity) -> Result<()> {
    db.prepare_cached("insert into oddities values(?, ?, ?, ?, 1) on conflict do update set n = n + 1")?.execute([
        day,
        app,
        message,
        what.text(),
    ])?;
    Ok(())
}

fn known_app(db: &Connection, app: &str) -> Result<bool> {
    db.prepare_cached("select 1 from apps where app = ?")?.exists([app])
}

fn known_version(db: &Connection, app: &str, version: &str) -> Result<bool> {
    Ok(db
        .prepare_cached("select 1 from versions where app = ? and version = ?")?
        .query_row([app, version], |_| Ok(()))
        .optional()?
        .is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_of_the_first_version_is_brought_up_to_date() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("say-so.db");
        let old = Connection::open(&file).unwrap();
        old.execute_batch(
            "create table reports(
                 row integer primary key autoincrement,
                 id text not null unique, day text not null, app text not null, version text not null, kind text not null, body text not null,
                 named text, problem text, passed_on integer not null default 0);
             create index reports_by_day on reports(day);
             create index reports_by_problem on reports(problem);
             create index reports_waiting on reports(day) where named is null;
             create index reports_to_pass_on on reports(day) where passed_on = 0;
             create table issues(
                 repository text, about text, app text not null, number integer not null, opened text not null, body text not null,
                 written integer not null, closed integer, settled integer not null, primary key(repository, about)) without rowid;
             insert into reports values(3, 'a', '2026-12-28', 'example', '1', 'fault', '{}', '[]', 'p', 1);
             insert into reports values(7, 'b', '2026-12-29', 'example', '1', 'problem', '{}', null, null, 0);
             insert into reports values(8, 'c', '2026-12-29', 'example', '1', 'problem',
                 replace(hex(zeroblob(200000)), '00', 'I am Jane'), null, null, 0); -- more pages than the new tables use again
             delete from reports where id = 'c';",
        )
        .unwrap();
        drop(old);
        let read = || {
            let store = Store::open(&file).unwrap();
            let mut all = store
                .db
                .prepare("select row, id, day, app, version, kind, body, named, problem, passed_on, mark from reports")
                .unwrap();
            let all =
                all.query_map([], |row| (0..11).map(|i| row.get::<_, rusqlite::types::Value>(i)).collect::<Result<Vec<_>>>());
            all.unwrap().collect::<Result<Vec<_>>>().unwrap()
        };
        let has_jane = || std::fs::read(&file).unwrap().windows(9).any(|part| part == b"I am Jane");
        assert!(has_jane(), "deleted, but still in the file");
        let reports = read();
        assert!(!has_jane());
        let text = |text: &str| rusqlite::types::Value::from(text.to_owned());
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0][..2], [3.into(), text("a")]);
        assert_eq!(reports[0][7..10], [text("[]"), text("p"), 1.into()]);
        assert_ne!(reports[0][10], reports[1][10]);
        assert_eq!(read(), reports, "only once");
        let tables = |store: &Store| {
            let mut all = store.db.prepare("select name, sql from sqlite_schema order by name").unwrap();
            let all = all.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
            all.collect::<Result<Vec<(String, Option<String>)>>>().unwrap()
        };
        let store = Store::open(&file).unwrap();
        assert_eq!(tables(&store), tables(&Store::in_memory()), "as in a new one");

        store
            .db
            .execute("update reports set body = replace(hex(zeroblob(200000)), '00', 'I am Jane') where id = 'b'", [])
            .unwrap();
        store.db.execute("delete from reports where id = 'b'", []).unwrap();
        store.db.query_row("pragma wal_checkpoint", [], |_| Ok(())).unwrap(); // As it happens by itself every 1,000 pages
        store.db.execute("insert into apps values('another')", []).unwrap();
        assert!(!has_jane(), "deleted means overwritten");
        let log = std::fs::read(folder.path().join("say-so.db-wal")).unwrap();
        assert!(!log.windows(9).any(|part| part == b"I am Jane"), "also in the log");
        store.db.pragma_update(None, "user_version", VERSION + 1).unwrap();
        drop(store);
        assert!(Store::open(&file).is_err(), "of a newer version");
    }
}
