//! The questions the dashboard asks of the sums.
use crate::messages::Step;
use rusqlite::{Connection, Result, Row, ToSql, named_params};
use std::collections::BTreeMap;

/// A sum that may hold doubles: `most` with every message that was sent again, `least` without them.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Sum {
    pub least: i64,
    pub most: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Used {
    pub label: String,
    /// Messages, so one for each day somebody used it
    pub all: Sum,
    pub new: Sum,
}

pub struct Feature {
    pub name: String,
    /// Of the messages that said what was used, how many named it: by step, then in all
    pub steps: [i64; 4],
    pub share: f64,
}

pub struct Doubt {
    pub what: String,
    pub app: String,
    pub n: i64,
}

pub struct Kept {
    pub day: String,
    pub app: String,
    pub version: String,
    pub kind: String,
    pub body: String,
}

/// What is asked about: one app or all, from a day on.
pub struct Asked<'a> {
    pub db: &'a Connection,
    pub app: Option<&'a str>,
    pub from: &'a str,
}

/// Sums of the messages with a flag, or of all
fn sums(column: &str) -> String {
    format!("coalesce(sum({column}) filter (where again = 0), 0), coalesce(sum({column}), 0)")
}

fn used(row: &Row) -> Result<Used> {
    let sum = |i| Ok::<_, rusqlite::Error>(Sum { least: row.get(i)?, most: row.get(i + 1)? });
    Ok(Used { label: row.get(0)?, all: sum(1)?, new: sum(3)? })
}

impl Asked<'_> {
    fn list<T>(&self, sql: &str, read: impl FnMut(&Row) -> Result<T>) -> Result<Vec<T>> {
        let app: &dyn ToSql = &self.app;
        self.db.prepare(sql)?.query_map(named_params! { ":app": app, ":from": self.from }, read)?.collect()
    }

    fn by(&self, label: &str, column: &str, order: &str) -> Result<Vec<Used>> {
        let (all, new) = (sums(column), sums("ever"));
        self.list(
            &format!("select {label} as label, {all}, {new} from users where day >= :from and (:app is null or app = :app) group by label order by {order}"),
            used,
        )
    }

    pub fn days(&self) -> Result<Vec<Used>> {
        self.by("day", "n", "label")
    }

    /// By the Monday they begin with
    pub fn weeks(&self) -> Result<Vec<Used>> {
        self.by("date(day, 'weekday 0', '-6 days')", "week", "label")
    }

    pub fn months(&self) -> Result<Vec<Used>> {
        self.by("substr(day, 1, 7)", "month", "label")
    }

    pub fn apps(&self) -> Result<Vec<Used>> {
        self.by("app", "n", "3 desc")
    }

    pub fn versions(&self) -> Result<Vec<Used>> {
        self.by("case when :app is null then app || ' ' || version else version end", "n", "3 desc")
    }

    pub fn systems(&self) -> Result<Vec<Used>> {
        self.by("trim(system || ' ' || system_version)", "n", "3 desc")
    }

    /// Of one app, or nothing: features of different apps don't compare.
    pub fn features(&self) -> Result<Vec<Feature>> {
        let told: i64 = self
            .list("select coalesce(sum(told), 0) from users where day >= :from and app = :app", |row| row.get(0))?
            .first()
            .copied()
            .unwrap_or(0);
        let step = |step: Step| format!("coalesce(sum(n) filter (where step = '{}'), 0)", step.text());
        self.list(
            &format!(
                "select feature, {}, coalesce(sum(n), 0) from features left join (select * from uses where day >= :from) as uses using (app, feature)
                 where app = :app group by feature order by 6 desc, feature",
                Step::ALL.map(step).join(", ")
            ),
            |row| {
                let steps = [row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?];
                Ok(Feature { name: row.get(0)?, steps, share: row.get::<_, i64>(5)? as f64 / told.max(1) as f64 })
            },
        )
    }

    pub fn doubts(&self) -> Result<Vec<Doubt>> {
        self.list(
            "select message || ': ' || what, app, sum(n) from oddities where day >= :from and (:app is null or app in (:app, '')) group by 1, app order by 3 desc",
            |row| Ok(Doubt { what: row.get(0)?, app: row.get(1)?, n: row.get(2)? }),
        )
    }

    /// Days of which over a fifth is doubtful, and why. In a small crowd that says nothing, so only from 100 messages on.
    pub fn doubtful_days(&self) -> Result<BTreeMap<String, String>> {
        let days = self.list(
            "with used as (select day, sum(n) as n, sum(n * again) as again, sum(odd) as odd from users
                           where day >= :from and (:app is null or app = :app) group by day),
                  -- What can't be told by app only counts against all of them
                  refused as (select day, sum(n) as n from oddities
                              where day >= :from and :app is null and app = '' and message = 'count' group by day),
                  doubtful as (
                      select day, 'came from one network' as why from networks
                      where day >= :from and (:app is null or app = :app) and total >= 100 and largest * 5 > total
                      union select day, 'may be counted twice' from used where n >= 100 and again * 5 > n
                      union select day, 'named something unknown' from used where n >= 100 and odd * 5 > n
                      union select day, 'was refused' from refused left join used using (day)
                      where refused.n + coalesce(used.n, 0) >= 100 and refused.n * 5 > refused.n + coalesce(used.n, 0))
             select day, group_concat(why, ', ') from doubtful group by day",
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(days.into_iter().collect())
    }

    pub fn reports(&self) -> Result<Vec<Used>> {
        self.list(
            "select kind, count(*), count(*), 0, 0 from reports where day >= :from and (:app is null or app = :app) group by kind order by 2 desc",
            used,
        )
    }

    pub fn newest_reports(&self) -> Result<Vec<Kept>> {
        self.list(
            "select day, app, version, kind, body from reports where day >= :from and (:app is null or app = :app) order by day desc, rowid desc limit 20",
            |row| Ok(Kept { day: row.get(0)?, app: row.get(1)?, version: row.get(2)?, kind: row.get(3)?, body: row.get(4)? }),
        )
    }
}

pub fn all_apps(db: &Connection) -> Result<Vec<String>> {
    db.prepare("select app from apps order by app")?.query_map([], |row| row.get(0))?.collect()
}
