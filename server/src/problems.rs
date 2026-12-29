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
    pub id: String,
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

pub struct Issue {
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

    /// Problems of an app that could have an issue in this repository and have none, the most reported first.
    pub fn without_issue(&self, app: &str, repository: &str, most: i64) -> Result<Vec<Known>> {
        let sql = format!(
            "select {} from problems where app = ?1 and named
             and not exists(select 1 from issues where repository = ?2 and about = problems.id) order by n desc, id limit ?3",
            Known::COLUMNS
        );
        self.db.prepare_cached(&sql)?.query_map(params![app, repository, most], Known::from)?.collect()
    }

    /// Reports that a person wrote before today and that have no issue in this repository, oldest first
    pub fn written_without_issue(&self, app: &str, repository: &str, today: &str, most: i64) -> Result<Vec<Written>> {
        self.db
            .prepare_cached(
                "select id, version, body ->> 'system', day from reports where kind = 'problem' and app = ?1 and day < ?3
                 and not exists(select 1 from issues where repository = ?2 and about = 'written ' || reports.number)
                 order by day, row limit ?4",
            )?
            .query_map(params![app, repository, today, most], |row| {
                Ok(Written { id: row.get(0)?, version: row.get(1)?, system: row.get(2)?, day: row.get(3)? })
            })?
            .collect()
    }

    /// The number that stands for a report in its issue, from now on. None if the report was deleted meanwhile.
    pub fn number(&mut self, app: &str, id: &str) -> Result<Option<i64>> {
        let tx = self.db.transaction()?;
        let known: Option<Option<i64>> =
            tx.query_row("select number from reports where id = ?", [id], |row| row.get(0)).optional()?;
        let number = match known {
            Some(None) => tx.query_row(
                "insert into last_numbers values(?, 1) on conflict do update set last = last + 1 returning last",
                [app],
                |row| row.get(0),
            )?,
            Some(number) => return Ok(number),
            None => return Ok(None),
        };
        tx.execute("update reports set number = ? where id = ?", params![number, id])?;
        tx.commit()?;
        Ok(Some(number))
    }

    /// An issue has this number, which a restored backup may not know.
    pub fn number_is_used(&self, app: &str, number: u32) -> Result<()> {
        self.db.execute(
            "insert into last_numbers values(?, ?) on conflict do update set last = max(last, excluded.last)",
            params![app, number],
        )?;
        Ok(())
    }

    /// How many issues were opened for an app on a day
    pub fn opened(&self, app: &str, day: &str) -> Result<Opened> {
        let sql = "select count(*), count(*) filter (where about like 'written %') from issues where app = ? and opened = ?";
        self.db.prepare_cached(sql)?.query_row([app, day], |row| Ok(Opened { all: row.get(0)?, written: row.get(1)? }))
    }

    /// The issues in a repository about an app's problems
    pub fn issues(&self, app: &str, repository: &str) -> Result<Vec<Issue>> {
        self.db
            .prepare_cached(
                "select about, number, body, written, closed is not null, not settled and exists(
                     select 1 from reported join versions using(version)
                     where problem = about and versions.app = issues.app and announced > closed)
                 from issues where app = ? and repository = ? and exists(select 1 from problems where id = about) order by written",
            )?
            .query_map([app, repository], |row| {
                Ok(Issue {
                    about: row.get(0)?,
                    number: row.get(1)?,
                    body: row.get(2)?,
                    written: row.get(3)?,
                    closed: row.get(4)?,
                    came_back: row.get(5)?,
                })
            })?
            .collect()
    }

    /// We opened an issue.
    #[allow(clippy::too_many_arguments)]
    pub fn issue_opened(
        &self,
        repository: &str,
        about: &str,
        app: &str,
        number: i64,
        body: &str,
        day: &str,
        now: i64,
    ) -> Result<()> {
        self.db.execute(
            "insert or ignore into issues values(?, ?, ?, ?, ?, ?, ?, null, 0)",
            params![repository, about, app, number, day, body, now],
        )?;
        Ok(())
    }

    /// We wrote an issue's text, and it is open.
    pub fn issue_written(&self, repository: &str, about: &str, body: &str, now: i64) -> Result<()> {
        self.db.execute(
            "update issues set body = ?, written = ?, closed = null where repository = ? and about = ?",
            params![body, now, repository, about],
        )?;
        Ok(())
    }

    /// What GitHub says about an issue.
    pub fn issue_is(&self, repository: &str, number: i64, closed: Option<i64>, settled: bool) -> Result<()> {
        self.db.execute(
            "update issues set closed = ?, settled = ? where repository = ? and number = ?",
            params![closed, settled, repository, number],
        )?;
        Ok(())
    }
}
