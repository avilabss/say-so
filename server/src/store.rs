//! Everything that is kept: sums of the counts, and reports until they are 90 days old. No message of a count is ever stored.
use crate::messages::{Count, First, Report};
use rusqlite::{Connection, OptionalExtension, Result, params};
use std::path::Path;

/// Google's data safety form counts deletion within 90 days as a way for people to have data deleted
const KEEP_REPORTS_DAYS: i64 = 90;
/// Keeps invented messages from filling the disk of a small server. At 2 KB each that is a million reports
const MOST_REPORT_BYTES: i64 = 2 << 30;
/// Invented system versions could make a new row each. Beyond this many a day they are left out; real use stays far below
const MOST_ROWS_A_DAY: i64 = 50_000;

/// `again` keeps messages that may be doubles apart, so that a sum can be shown with and without them.
const TABLES: &str = "
create table if not exists apps(app text primary key) without rowid;
create table if not exists versions(app text, version text, primary key(app, version)) without rowid;
create table if not exists features(app text, feature text, primary key(app, feature)) without rowid;
create table if not exists users(
    day text, app text, version text, system text, system_version text, again integer,
    n integer not null, week integer not null, month integer not null, ever integer not null,
    told integer not null, -- how many of n said which features were used
    primary key(day, app, version, system, system_version, again)) without rowid;
create table if not exists uses(
    day text, app text, version text, system text, feature text, step text, n integer not null,
    primary key(day, app, version, system, feature, step)) without rowid;
create table if not exists oddities(
    day text, app text, what text, n integer not null, primary key(day, app, what)) without rowid;
create table if not exists networks(
    day text, app text, largest integer not null, total integer not null, primary key(day, app)) without rowid;
create table if not exists reports(
    id text primary key, day text not null, app text not null, version text not null, kind text not null, body text not null);
create index if not exists reports_by_day on reports(day);
";

/// For counts of a version that nobody announced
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

pub struct Store(pub Connection);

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
        db.execute_batch(TABLES)?;
        db.set_prepared_statement_cache_capacity(64);
        Ok(Store(db))
    }

    /// Makes an app's version known, and adds to its features.
    pub fn announce(&mut self, app: &str, version: &str, features: &[String]) -> Result<()> {
        let tx = self.0.transaction()?;
        tx.execute("insert or ignore into apps values(?)", [app])?;
        tx.execute("insert or ignore into versions values(?, ?)", [app, version])?;
        for feature in features {
            tx.execute("insert or ignore into features values(?, ?)", [app, feature])?;
        }
        tx.commit()
    }

    /// Adds a message to the sums of `day`. False if the app is unknown.
    pub fn count(&mut self, count: &Count) -> Result<bool> {
        if !known_app(&self.0, &count.app)? {
            self.odd(&count.day, "", Oddity::UnknownApp)?;
            return Ok(false);
        }
        let tx = self.0.transaction()?;
        let Count { app, system, day, .. } = count;
        let version = if known_version(&tx, app, &count.version)? {
            &count.version
        } else {
            odd(&tx, day, app, Oddity::UnknownVersion)?;
            OTHER
        };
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
        drop(row);
        let first = |flag| count.first.contains(&flag) as i64;
        tx.prepare_cached(
            "insert into users values(?, ?, ?, ?, ?, ?, 1, ?, ?, ?, ?) on conflict do update set n = n + 1,
             week = week + excluded.week, month = month + excluded.month, ever = ever + excluded.ever, told = told + excluded.told",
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
        ])?;
        for (feature, step) in count.used.iter().flatten() {
            let mut known = tx.prepare_cached("select 1 from features where app = ? and feature = ?")?;
            if known.exists([app, feature])? {
                tx.prepare_cached("insert into uses values(?, ?, ?, ?, ?, ?, 1) on conflict do update set n = n + 1")?
                    .execute([day, app, version, system, feature, step.text()])?;
            } else {
                odd(&tx, day, app, Oddity::UnknownFeature)?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// Keeps a report. One that is here already is a resend, and as good as kept.
    pub fn report(&self, report: &Report, today: &str) -> Result<Kept> {
        let Report { id, app, version, kind, .. } = report;
        if !known_app(&self.0, app)? {
            self.odd(today, "", Oddity::UnknownApp)?;
            return Ok(Kept::Unknown);
        }
        if !known_version(&self.0, app, version)? {
            self.odd(today, app, Oddity::UnknownVersion)?;
            return Ok(Kept::Unknown);
        }
        let bytes: i64 = self.0.prepare_cached("select (page_count - freelist_count) * page_size from pragma_page_count, pragma_freelist_count, pragma_page_size")?.query_row([], |row| row.get(0))?;
        if bytes > MOST_REPORT_BYTES {
            return Ok(Kept::Full);
        }
        let body = serde_json::to_string(report).expect("a report is plain data");
        self.0
            .prepare_cached("insert or ignore into reports values(?, ?, ?, ?, ?, ?)")?
            .execute([id, today, app, version, kind, &body])?;
        Ok(Kept::Yes)
    }

    pub fn odd(&self, day: &str, app: &str, what: Oddity) -> Result<()> {
        let app = if known_app(&self.0, app)? { app } else { "" };
        odd(&self.0, day, app, what)
    }

    /// How much of a day came from the busiest network. The counting starts anew with the server, so the fuller count stays.
    pub fn networks(&self, day: &str, app: &str, largest: u32, total: u32) -> Result<()> {
        self.0
            .prepare_cached(
                "insert into networks values(?, ?, ?, ?) on conflict do update set largest = excluded.largest, total = excluded.total
                 where excluded.total >= total",
            )?
            .execute(params![day, app, largest, total])?;
        Ok(())
    }

    pub fn forget_old_reports(&self, today: &str) -> Result<usize> {
        self.0.execute("delete from reports where day < date(?, ?)", params![today, format!("-{KEEP_REPORTS_DAYS} days")])
    }
}

fn odd(db: &Connection, day: &str, app: &str, what: Oddity) -> Result<()> {
    db.prepare_cached("insert into oddities values(?, ?, ?, 1) on conflict do update set n = n + 1")?.execute([
        day,
        app,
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
