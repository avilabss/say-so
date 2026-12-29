//! What reports have in common, and the issues about it, in the store
use crate::names::Problem;
use crate::store::{MOST_REPORT_BYTES, Store};
use rusqlite::{OptionalExtension, Result, Row, params};

/// A report on its way from the app to a problem
pub struct Kept {
    pub id: String,
    pub day: String,
    pub body: String,
}

/// One that can go to GlitchTip
pub struct Ready {
    pub id: String,
    pub body: String,
    pub named: String,
    pub problem: String,
}

pub struct Known {
    pub id: String,
    pub app: String,
    pub title: String,
    pub stack: String,
    pub stack_version: String,
    pub first: String,
    pub last: String,
    pub n: i64,
    pub notes: i64,
}

impl Known {
    const COLUMNS: &str = "problems.id, problems.app, title, stack, stack_version, first, last, n, notes";

    fn from(row: &Row) -> Result<Known> {
        Ok(Known {
            id: row.get(0)?,
            app: row.get(1)?,
            title: row.get(2)?,
            stack: row.get(3)?,
            stack_version: row.get(4)?,
            first: row.get(5)?,
            last: row.get(6)?,
            n: row.get(7)?,
            notes: row.get(8)?,
        })
    }
}

/// A report that a person wrote, as far as an issue tells of it
pub struct Written {
    pub mark: String,
    pub version: String,
    pub system: String,
    /// When it came in, by our clock
    pub day: String,
}

pub struct Opened {
    pub all: i64,
    /// About what people wrote
    pub written: i64,
}

/// An issue of ours, as GitHub has it
pub struct Found {
    /// The app, and what about it. None if someone took our mark out
    pub about: Option<(String, String)>,
    pub number: i64,
    pub body: String,
    /// On which it was opened
    pub day: String,
    pub closed: Option<i64>,
    pub settled: bool,
}

pub struct Issue {
    pub app: String,
    pub about: String,
    pub number: i64,
    pub body: String,
    pub written: i64,
    /// A version that was announced after it was closed still has the problem
    pub came_back: bool,
    pub closed: bool,
}

impl Store {
    /// Those without names, oldest first. `after` is a row that has been looked at.
    pub fn waiting(&self, after: i64) -> Result<Vec<(i64, Kept)>> {
        self.db
            .prepare_cached(
                // 50 at once are 3 MB at most
                "select row, id, day, body from reports where named is null and kind <> 'problem' and row > ?
                 order by row limit 50",
            )?
            .query_map([after], |row| Ok((row.get(0)?, Kept { id: row.get(1)?, day: row.get(2)?, body: row.get(3)? })))?
            .collect()
    }

    /// Adds a report to its problem, in one step with all that is counted about it. When the disk is as full as it may be, the
    /// report goes on waiting for its names.
    pub fn found(&mut self, id: &str, problem: &Problem, named: &str) -> Result<()> {
        if self.report_bytes + named.len() as i64 > MOST_REPORT_BYTES {
            return Ok(());
        }
        let tx = self.db.transaction()?;
        let changed = tx.execute(
            "update reports set named = ?, problem = ? where id = ? and named is null",
            [named, problem.id.as_str(), id],
        )?;
        if changed == 0 {
            return Ok(()); // Deleted meanwhile
        }
        tx.execute(
            "insert into problems select ?1, app, kind, ?3, ?4, ?5, version, day, day, 1, body ->> 'note' is not null
             from reports where id = ?2
             on conflict do update set n = n + 1, notes = notes + excluded.notes, first = min(first, excluded.first),
             last = max(last, excluded.last)",
            params![problem.id, id, problem.title, problem.named, problem.stack],
        )?;
        tx.execute(
            "insert into reported select problem, version, body ->> 'system', 1 from reports where id = ?
             on conflict do update set n = n + 1",
            [id],
        )?;
        // The lines of the newest version are the ones that still can be found in the code
        tx.execute(
            "update problems set stack = ?3, stack_version = r.version from reports r, versions new, versions old
             where problems.id = ?1 and problems.named = ?4 and r.id = ?2 and new.app = r.app and new.version = r.version
             and old.app = r.app and old.version = stack_version and new.announced > old.announced",
            params![problem.id, id, problem.stack, problem.named],
        )?;
        tx.commit()?;
        self.report_bytes += named.len() as i64;
        Ok(())
    }

    /// The next that GlitchTip should get. Only one, as it can be deleted while another is on its way.
    pub fn to_pass_on(&self) -> Result<Option<Ready>> {
        self.db
            .prepare_cached(
                "select id, body, named, problem from reports where passed_on = 0 and named is not null order by day limit 1",
            )?
            .query_row([], |row| Ok(Ready { id: row.get(0)?, body: row.get(1)?, named: row.get(2)?, problem: row.get(3)? }))
            .optional()
    }

    pub fn passed_on(&self, id: &str) -> Result<()> {
        self.db.prepare_cached("update reports set passed_on = 1 where id = ?")?.execute([id])?;
        Ok(())
    }

    pub fn problem(&self, id: &str) -> Result<Option<Known>> {
        let sql = format!("select {} from problems where id = ?", Known::COLUMNS);
        self.db.prepare_cached(&sql)?.query_row([id], Known::from).optional()
    }

    /// Where a problem was seen: version, system, reports. Newest version first.
    pub fn seen(&self, problem: &str) -> Result<Vec<(String, String, i64)>> {
        self.db
            .prepare_cached(
                "select version, system, reported.n from reported join problems on id = problem
                 left join versions using(app, version) where problem = ? order by announced desc, version, reported.n desc",
            )?
            .query_map([problem], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect()
    }

    /// The most reported problem of an app that could have an issue in this repository and has none
    pub fn without_issue(&self, app: &str, repository: i64) -> Result<Option<Known>> {
        let sql = format!(
            "select {} from problems where app = ?1 and named
             and not exists(select 1 from issues where repository = ?2 and about = problems.id and issues.app = problems.app) order by n desc, id limit 1",
            Known::COLUMNS
        );
        self.db.prepare_cached(&sql)?.query_row(params![app, repository], Known::from).optional()
    }

    /// The oldest report that a person wrote before today and that has no issue. One in a repository that the app had before counts
    pub fn written_without_issue(&self, app: &str, today: &str) -> Result<Option<Written>> {
        self.db
            .prepare_cached(
                "select mark, version, body ->> 'system', day from reports where kind = 'problem' and app = ? and day < ?
                 and not exists(select 1 from issues where about = 'written ' || mark and issues.app = reports.app) order by day, row limit 1",
            )?
            .query_row([app, today], |row| {
                Ok(Written { mark: row.get(0)?, version: row.get(1)?, system: row.get(2)?, day: row.get(3)? })
            })
            .optional()
    }

    /// How many issues were opened for an app on a day. One that only its text tells about counts for each app and as written, as people
    /// can edit that. So for the rest of a day on which a backup was restored there may be fewer new issues, but never too many.
    pub fn opened(&self, app: &str, day: &str) -> Result<Opened> {
        let sql = "select count(*), count(*) filter (where not certain or about like 'written %') from issues
                   where opened = ? and (app = ? or not certain)";
        self.db.prepare_cached(sql)?.query_row([day, app], |row| Ok(Opened { all: row.get(0)?, written: row.get(1)? }))
    }

    /// The issues in a repository about problems, the longest unchanged first
    pub fn issues(&self, repository: i64) -> Result<Vec<Issue>> {
        self.db
            .prepare_cached(
                "select app, about, number, body, written, closed is not null, not settled and exists(
                     select 1 from reported join versions using(version)
                     where problem = about and versions.app = known_issues.app and announced > closed)
                 from known_issues where repository_id = ? and exists(select 1 from problems where id = about) order by written",
            )?
            .query_map([repository], |row| {
                Ok(Issue {
                    app: row.get(0)?,
                    about: row.get(1)?,
                    number: row.get(2)?,
                    body: row.get(3)?,
                    written: row.get(4)?,
                    closed: row.get(5)?,
                    came_back: row.get(6)?,
                })
            })?
            .collect()
    }

    /// The repository that has this name now. An older one with it is gone, so no number leads to its issues any more. They still
    /// count as opened.
    pub fn repository_is(&self, repository: i64, name: &str) -> Result<()> {
        self.db.execute("insert or replace into repositories values(?, ?)", params![repository, name])?;
        Ok(())
    }

    /// We opened an issue, on this day by GitHub's clock.
    #[allow(clippy::too_many_arguments)]
    pub fn issue_opened(
        &self,
        repository: i64,
        number: i64,
        app: &str,
        about: &str,
        body: &str,
        day: &str,
        now: i64,
    ) -> Result<()> {
        self.db.execute(
            "insert into issues values(?, ?, ?, ?, 1, ?, ?, ?, null, 0)",
            params![repository, number, app, about, day, body, now],
        )?;
        Ok(())
    }

    /// What a repository has, all of it at once: until the last is read, one with a copied mark looks like the only one. What we know
    /// already stays, so that no later edit changes what a number leads to.
    pub fn issues_found(&self, repository: i64, found: &[Found], now: i64) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        for issue in found {
            let (app, about) = issue.about.as_ref().map(|(app, about)| (app, about)).unzip();
            self.db.execute(
                "insert or ignore into issues values(?, ?, ?, ?, 0, ?, ?, ?, null, 0)",
                params![repository, issue.number, app, about, issue.day, issue.body, now],
            )?;
            self.issue_is(repository, issue.number, issue.closed, issue.settled)?;
        }
        tx.commit()
    }

    /// We wrote an issue's text, and it is open.
    pub fn issue_written(&self, repository: i64, number: i64, body: &str, now: i64) -> Result<()> {
        self.db.execute(
            "update issues set body = ?, written = ?, closed = null where repository = ? and number = ?",
            params![body, now, repository, number],
        )?;
        Ok(())
    }

    /// What GitHub says about an issue.
    pub fn issue_is(&self, repository: i64, number: i64, closed: Option<i64>, settled: bool) -> Result<()> {
        self.db.execute(
            "update issues set closed = ?, settled = ? where repository = ? and number = ?",
            params![closed, settled, repository, number],
        )?;
        Ok(())
    }
}
