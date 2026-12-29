//! Keeps the issues on GitHub as the problems are. Every round compares all of them, so a missed one does no harm.
use crate::messages::DAY;
use crate::problems::{Found, Known, Written};
use crate::receive::Receiver;
use crate::settings::GitHub;
use aws_lc_rs::{rand::SystemRandom, rsa::KeyPair, signature::RSA_PKCS1_SHA256};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use rustls_pki_types::{PrivateKeyDer, pem::PemObject};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::BTreeSet, collections::HashMap, thread::sleep, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use ureq::{Agent, Body, http::Response};

/// For each app and day, since invented reports can point at real functions
const MOST_NEW_A_DAY: i64 = 10;
/// Of those, about what people wrote, which anyone can invent too. They come first, and which ones are due is settled when the day
/// begins, so no number of problems takes their place. Half, so that a flood of them leaves as many for problems
const MOST_WRITTEN_A_DAY: i64 = 5;
/// Counts change all the time, and each change of an issue is one of the 500 changes an hour that GitHub allows
const SECONDS_BETWEEN_CHANGES: i64 = 3600;
/// Twelve rounds an hour stay under those 500 with this, new ones included
const MOST_CHANGES_A_ROUND: usize = 30;
/// https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api asks for a second between changes
const PAUSE: Duration = Duration::from_secs(1);
/// Its longest page
const PAGE: usize = 100;

pub struct Bridge {
    agent: Agent,
    settings: GitHub,
    key: KeyPair,
    pause: Duration,
    /// How GitHub names us as the author of an issue
    author: Option<String>,
    /// When a repository was last read whole, so that only what changed since has to be read. Not kept over a restart, which so
    /// reads everything once more
    read: HashMap<i64, i64>,
    /// GitHub asked to be left alone until then
    not_before: i64,
    /// So that each begins with another repository
    rounds: usize,
}

enum Trouble {
    /// Stop everything until then
    Limited(i64),
    /// The issue was deleted or moved to another repository
    Gone,
    Other(String),
}

impl<E: std::error::Error> From<E> for Trouble {
    fn from(error: E) -> Trouble {
        Trouble::Other(error.to_string())
    }
}

#[derive(Deserialize)]
struct Token {
    token: String,
    /// The one that we asked for
    repositories: Vec<Numbered>,
}

#[derive(Deserialize)]
struct Numbered {
    id: i64,
}

#[derive(Deserialize)]
struct Ourselves {
    slug: String,
}

#[derive(Deserialize)]
struct Listed {
    number: i64,
    user: Option<Author>,
    body: Option<String>,
    created_at: String,
    closed_at: Option<String>,
    state_reason: Option<String>,
}

#[derive(Deserialize)]
struct Author {
    login: String,
}

#[derive(Deserialize)]
struct Opened {
    number: i64,
    created_at: String,
}

impl Bridge {
    pub fn new(agent: Agent, settings: GitHub) -> Result<Bridge, String> {
        let wrong = |error: &dyn std::fmt::Display| format!("SAY_SO_GITHUB_KEY is not a private key from GitHub: {error}");
        let key = match PrivateKeyDer::from_pem_slice(settings.key.as_bytes()).map_err(|error| wrong(&error))? {
            PrivateKeyDer::Pkcs1(key) => KeyPair::from_der(key.secret_pkcs1_der()),
            PrivateKeyDer::Pkcs8(key) => KeyPair::from_pkcs8(key.secret_pkcs8_der()),
            _ => return Err(wrong(&"not RSA")),
        };
        let key = key.map_err(|error| wrong(&error))?;
        Ok(Bridge { agent, settings, key, pause: PAUSE, author: None, read: HashMap::new(), not_before: 0, rounds: 0 })
    }

    /// Everything once. Says what didn't work.
    pub fn round(&mut self, receiver: &Receiver, now: OffsetDateTime) -> Result<(), String> {
        let seconds = now.unix_timestamp();
        if seconds < self.not_before {
            return Err(format!("GitHub asked for a pause of {} more seconds", self.not_before - seconds));
        }
        let mut troubles = vec![];
        let mut changes = MOST_CHANGES_A_ROUND;
        let repositories: BTreeSet<String> = self.settings.issues.iter().map(|(_, repository)| repository.clone()).collect();
        let mut repositories = Vec::from_iter(repositories);
        // Another one first in each round, as the changes of hundreds of old issues in one can use up all of a round
        let first = self.rounds % repositories.len().max(1);
        repositories.rotate_left(first);
        self.rounds = self.rounds.wrapping_add(1);
        let mut read = vec![];
        for repository in &repositories {
            match self.read_and_open(receiver, repository, now, &mut changes) {
                Ok(at) => read.push(at),
                Err(trouble) => {
                    if self.note(trouble, repository, &mut troubles) {
                        return Err(troubles.join("; "));
                    }
                }
            }
        }
        // After every new one, for the same reason
        for at in &read {
            if let Err(trouble) = self.write_changes(receiver, at, seconds, &mut changes)
                && self.note(trouble, at.name, &mut troubles)
            {
                break;
            }
        }
        if troubles.is_empty() { Ok(()) } else { Err(troubles.join("; ")) }
    }

    /// For the dashboard. True if this round has to end.
    fn note(&mut self, trouble: Trouble, repository: &str, troubles: &mut Vec<String>) -> bool {
        let (is_the_end, why) = match trouble {
            Trouble::Limited(until) => {
                self.not_before = until;
                (true, "GitHub asked for a pause".into())
            }
            Trouble::Gone => (false, format!("{repository} isn't there, was renamed, or the GitHub App isn't installed on it")),
            Trouble::Other(why) => (false, format!("{repository}: {why}")),
        };
        troubles.push(why);
        is_the_end
    }

    /// Reads a repository before anything is written there. So an issue whose opening was never confirmed is found, and one that a
    /// restored backup doesn't know, with its day.
    fn read_and_open<'a>(
        &mut self,
        receiver: &Receiver,
        name: &'a str,
        now: OffsetDateTime,
        changes: &mut usize,
    ) -> Result<Repository<'a>, Trouble> {
        let us = self.sign(now)?;
        let author = match &self.author {
            Some(author) => author.clone(),
            None => {
                let ourselves: Ourselves = self.get(&us, "app")?;
                self.author.insert(format!("{}[bot]", ourselves.slug)).clone()
            }
        };
        let installed: Numbered = self.get(&us, &format!("repos/{name}/installation"))?;
        // For this repository and an hour, with no more rights than needed
        let (_, short) = name.split_once('/').expect("the settings are checked");
        let limits = json!({ "repositories": [short], "permissions": { "issues": "write" } });
        let token: Token = self.post(&us, &format!("app/installations/{}/access_tokens", installed.id), &limits)?;
        let id = token.repositories.first().ok_or_else(|| Trouble::Other("GitHub didn't tell its number".into()))?.id;
        let at = Repository { id, name, token: token.token };
        // Before anything is opened there, or a number could lead to what the old one of this name had
        receiver.store().repository_is(at.id, name)?;

        let since = self.read.get(&at.id).copied().unwrap_or(0);
        self.read_issues(receiver, &at, &author, since, now.unix_timestamp())?;
        // All that was read is kept, whatever fails below. Each issue that is opened is kept at once too, and one without an answer
        // ends this visit and is found in the next. A minute less, as their clock and ours can differ
        self.read.insert(at.id, now.unix_timestamp() - 60);

        let today = now.date().format(DAY)?;
        let mut visit = Visit { bridge: self, receiver, at: &at, now: now.unix_timestamp(), today, changes };
        for (app, _) in self.settings.issues.iter().filter(|(_, known)| known == name) {
            visit.open_written(app)?;
            visit.open_new(app)?;
        }
        Ok(at)
    }

    fn write_changes(&self, receiver: &Receiver, at: &Repository, now: i64, most: &mut usize) -> Result<(), Trouble> {
        // Not in the loop's head, which would keep the store locked for all of the loop
        let issues = receiver.store().issues(at.id)?;
        for issue in issues {
            let is_here = |(app, known): &(String, String)| *app == issue.app && known == at.name;
            if *most == 0 || issue.closed && !issue.came_back || !self.settings.issues.iter().any(is_here) {
                continue; // The last if the app has moved to another repository
            }
            let Some(problem) = receiver.store().problem(&issue.about)? else { continue };
            let text = body(&problem, &receiver.store().seen(&problem.id)?);
            if !issue.came_back && (text == issue.body || now - issue.written < SECONDS_BETWEEN_CHANGES) {
                continue;
            }
            let mut change = json!({ "body": text });
            if issue.came_back {
                change["state"] = "open".into();
            }
            *most -= 1;
            match self.patch(&at.token, &format!("repos/{}/issues/{}", at.name, issue.number), &change) {
                Ok(()) => receiver.store().issue_written(at.id, issue.number, &text, now)?,
                // Someone didn't want it, which is as good as "not planned"
                Err(Trouble::Gone) => receiver.store().issue_is(at.id, issue.number, Some(now), true)?,
                Err(trouble) => return Err(trouble),
            }
        }
        Ok(())
    }

    /// Learns which issues were closed or opened, and finds those that we opened but don't remember. So this also puts right what
    /// a restored backup doesn't know: `since` is then the beginning.
    fn read_issues(&self, receiver: &Receiver, at: &Repository, author: &str, since: i64, now: i64) -> Result<(), Trouble> {
        let since = OffsetDateTime::from_unix_timestamp(since)?.format(&Rfc3339)?;
        let mut found = vec![];
        for page in 1.. {
            // By the day of opening, which never changes: one that is changed meanwhile would move, and another slip past us
            let address = format!(
                "repos/{}/issues?state=all&sort=created&direction=asc&since={since}&per_page={PAGE}&page={page}",
                at.name
            );
            let listed: Vec<Listed> = self.get(&at.token, &address)?;
            for issue in &listed {
                // Anyone can write our mark into an issue of their own
                if issue.user.as_ref().is_none_or(|user| user.login != author) {
                    continue;
                }
                let body = issue.body.as_deref().unwrap_or_default();
                let closed = issue.closed_at.as_deref().map(|at| OffsetDateTime::parse(at, &Rfc3339)).transpose()?;
                // Only where that app's issues are opened now. A line that was copied here from another repository would look like the
                // only one while that can't be read
                let is_here = |app: &str| self.settings.issues.iter().any(|(known, name)| known == app && name == at.name);
                found.push(Found {
                    about: marked(body).filter(|(app, _)| is_here(app)).map(|(app, about)| (app.into(), about.into())),
                    number: issue.number,
                    body: body.into(),
                    day: day(&issue.created_at)?,
                    closed: closed.map(OffsetDateTime::unix_timestamp),
                    settled: matches!(issue.state_reason.as_deref(), Some("not_planned" | "duplicate")),
                });
            }
            if listed.len() < PAGE {
                break;
            }
        }
        receiver.store().issues_found(at.id, &found, now)?;
        Ok(())
    }

    /// Proves that we are the GitHub App, for the few minutes that a round takes:
    /// https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-json-web-token-jwt-for-a-github-app
    fn sign(&self, now: OffsetDateTime) -> Result<String, Trouble> {
        let now = now.unix_timestamp();
        // A minute back, as clocks differ. Ten minutes is the most it may last, and eight leave room for that minute at the end too
        let claims = json!({ "iat": now - 60, "exp": now + 8 * 60, "iss": self.settings.app });
        let part = |value: Value| BASE64_URL_SAFE_NO_PAD.encode(value.to_string());
        let text = format!("{}.{}", part(json!({ "alg": "RS256", "typ": "JWT" })), part(claims));
        let mut signature = vec![0; self.key.public_modulus_len()];
        let signed = self.key.sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), text.as_bytes(), &mut signature);
        signed.map_err(|_| Trouble::Other("the private key can't sign".into()))?;
        Ok(format!("{text}.{}", BASE64_URL_SAFE_NO_PAD.encode(signature)))
    }

    fn get<T: DeserializeOwned>(&self, token: &str, path: &str) -> Result<T, Trouble> {
        let request = self.agent.get(format!("{}/{path}", self.settings.api)).header("Authorization", format!("Bearer {token}"));
        Ok(answered(request.call()?)?.body_mut().read_json()?)
    }

    fn post<T: DeserializeOwned>(&self, token: &str, path: &str, what: &Value) -> Result<T, Trouble> {
        let request = self.agent.post(format!("{}/{path}", self.settings.api)).header("Authorization", format!("Bearer {token}"));
        Ok(answered(request.send_json(what)?)?.body_mut().read_json()?)
    }

    fn patch(&self, token: &str, path: &str, what: &Value) -> Result<(), Trouble> {
        let request =
            self.agent.patch(format!("{}/{path}", self.settings.api)).header("Authorization", format!("Bearer {token}"));
        answered(request.send_json(what)?)?;
        sleep(self.pause);
        Ok(())
    }
}

/// For the rest of a round
struct Repository<'a> {
    /// Another one if it was deleted and made anew, whose issues begin at 1 again
    id: i64,
    /// owner/name
    name: &'a str,
    token: String,
}

/// Opens issues in one repository in one round
struct Visit<'a> {
    bridge: &'a Bridge,
    receiver: &'a Receiver,
    at: &'a Repository<'a>,
    now: i64,
    /// As far as we know. GitHub says it with each issue that it opens, and a round can go on past midnight
    today: String,
    /// So many are left in this round
    changes: &'a mut usize,
}

impl Visit<'_> {
    fn open_new(&mut self, app: &str) -> Result<(), Trouble> {
        let begun = self.today.clone();
        // After midnight it is first the turn of what people wrote, in the next round
        while self.today == begun && self.left(app, false)? > 0 {
            // One at a time, and nobody can delete its reports until it is known to have an issue
            let alone = self.receiver.delivery();
            let Some(problem) = self.receiver.store().without_issue(app, self.at.id)? else { break };
            let text = body(&problem, &self.receiver.store().seen(&problem.id)?);
            self.open(app, &problem.id, &title(&problem.title), &text)?;
            drop(alone);
            sleep(self.bridge.pause);
        }
        Ok(())
    }

    /// One for each report that a person wrote, so that it isn't forgotten on the dashboard. Only once its day is over: GitHub shows
    /// the minute at which an issue was opened, and that would tell when somebody wrote to us.
    fn open_written(&mut self, app: &str) -> Result<(), Trouble> {
        while self.left(app, true)? > 0 {
            let alone = self.receiver.delivery(); // As with problems
            let Some(report) = self.receiver.store().written_without_issue(app, &self.today)? else { break };
            let title = format!("Someone had a problem with {} on {}", report.version, report.system);
            self.open(app, &format!("written {}", report.mark), &title, &written_body(app, &report))?;
            drop(alone);
            sleep(self.bridge.pause);
        }
        Ok(())
    }

    /// How many issues may still be opened, about what people wrote or about problems
    fn left(&self, app: &str, written: bool) -> Result<i64, Trouble> {
        let opened = self.receiver.store().opened(app, &self.today)?;
        let left = MOST_NEW_A_DAY - opened.all;
        let left = if written { left.min(MOST_WRITTEN_A_DAY - opened.written) } else { left };
        Ok(left.clamp(0, *self.changes as i64))
    }

    fn open(&mut self, app: &str, about: &str, title: &str, text: &str) -> Result<(), Trouble> {
        let issue = json!({ "title": title, "body": text });
        *self.changes -= 1;
        let opened: Opened = self.bridge.post(&self.at.token, &format!("repos/{}/issues", self.at.name), &issue)?;
        self.today = day(&opened.created_at)?;
        self.receiver.store().issue_opened(self.at.id, opened.number, app, about, text, &self.today, self.now)?;
        Ok(())
    }
}

/// The UTC day of a moment as GitHub writes it, always in UTC
fn day(moment: &str) -> Result<String, Trouble> {
    Ok(OffsetDateTime::parse(moment, &Rfc3339)?.date().format(DAY)?)
}

fn answered(mut answer: Response<Body>) -> Result<Response<Body>, Trouble> {
    let status = answer.status().as_u16();
    let number = |name: &str| answer.headers().get(name)?.to_str().ok()?.parse::<i64>().ok();
    let now = OffsetDateTime::now_utc().unix_timestamp();
    match status {
        200..=299 => Ok(answer),
        301 | 404 | 410 => Err(Trouble::Gone),
        403 | 429 if number("retry-after").is_some() => Err(Trouble::Limited(now + number("retry-after").unwrap_or(60))),
        403 | 429 if number("x-ratelimit-remaining") == Some(0) => {
            // The limits are counted by the hour
            Err(Trouble::Limited(number("x-ratelimit-reset").unwrap_or(now + 3600)))
        }
        // GitHub's advice for a limit that says nothing else
        429 => Err(Trouble::Limited(now + 60)),
        _ => {
            // The start of its JSON, which has the reason, for one line on the dashboard
            let why: String = answer.body_mut().read_to_string().unwrap_or_default().chars().take(300).collect();
            Err(Trouble::Other(format!("GitHub answered {status} {why}")))
        }
    }
}

/// Hidden in each issue, to know it again after a crash or a restored backup. Where someone took it out, a restored backup that
/// doesn't know the issue opens another
fn mark(app: &str, about: &str) -> String {
    format!("<!-- say-so {app} {about} -->")
}

/// The last, as ours is at the end, and a function's name before it could look like one
fn marked(body: &str) -> Option<(&str, &str)> {
    body.rsplit_once("<!-- say-so ")?.1.split_once(" -->")?.0.split_once(' ')
}

/// GitHub takes 256 characters, and names of generic functions can be longer. Lists show less than these 200
fn title(text: &str) -> String {
    if text.chars().count() <= 200 { text.into() } else { text.chars().take(199).chain(['…']).collect() }
}

/// Public, so only what our own symbols, our releases and our lists of systems say: no device, no number of a report and no word of
/// a sender.
fn body(problem: &Known, seen: &[(String, String, i64)]) -> String {
    let mut versions: Vec<(&str, Vec<String>)> = vec![];
    for (version, system, n) in seen {
        if versions.last().is_none_or(|(last, _)| last != version) {
            versions.push((version, vec![]));
        }
        versions.last_mut().expect("just added").1.push(format!("{system}: {n}"));
    }
    let rows: String = versions.iter().map(|(version, systems)| format!("| {version} | {} |\n", systems.join(", "))).collect();
    let reports = if problem.n == 1 { "1 report".into() } else { format!("{} reports", problem.n) };
    let notes = if problem.notes > 0 { format!(", {} with a note", problem.notes) } else { String::new() };
    let days =
        if problem.first == problem.last { problem.first.clone() } else { format!("{} to {}", problem.first, problem.last) };
    format!(
        "**{reports}**{notes}, {days}\n\n| Version | Reports |\n|---|---|\n{rows}\nOur own functions on the way there, in {}:\n\n```\n{}\n```\n\n\
         <sub>Say So keeps this text up to date, so write below it. After closing, a report from a version that was announced later \
         opens the issue again, unless it was closed as not planned.</sub>\n{}",
        problem.stack_version,
        problem.stack.replace('`', "'"),
        mark(&problem.app, &problem.id),
    )
}

/// Public, and the app promises that only we read what someone writes. So only the version that we announced, the system from our own
/// list and our day: no note, no device, no version of the system, which is the sender's text, no `id`, with which the report could
/// be deleted, and no address of the dashboard.
fn written_body(app: &str, report: &Written) -> String {
    let Written { mark: which, version, system, day } = report;
    format!(
        "Someone reported a problem with {version} on {system}. It came in on {day}.\n\n\
         What they wrote isn't here, because only we read it. We find it by the number of this issue.\n\n{}",
        mark(app, &format!("written {which}")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{names::Problem, numbers::Told, numbers::told, store::Store};
    use aws_lc_rs::{encoding::AsDer, rsa::KeySize, signature, signature::KeyPair as _};
    use axum::extract::{Path, Query, State};
    use axum::http::{HeaderMap, Method, StatusCode};
    use axum::{Json, Router, response::IntoResponse, response::Response, routing::any};
    use std::sync::{Arc, Mutex};
    use time::macros::datetime;

    const NOW: OffsetDateTime = datetime!(2026-12-28 10:00 UTC);
    const HOUR: time::Duration = time::Duration::HOUR;

    /// What GitHub would know. It answers as its documentation says, as far as we ask
    #[derive(Default)]
    struct There {
        issues: Vec<Value>,
        /// Their names, each at its ID
        repositories: Vec<String>,
        /// Fails once when asked for this page of issues
        fails_at: Option<usize>,
        public_key: Vec<u8>,
        /// When it opens issues
        today: &'static str,
        /// Opens the next issue, but the answer gets lost
        loses_answer: bool,
        writes: usize,
        /// Someone deletes this report while the next issue is opened
        deletes: Option<(Arc<Receiver>, String)>,
        /// That had to wait for the issue
        deleting_waited: bool,
        /// Answers this once instead
        refuses: Option<(StatusCode, &'static str)>,
    }
    type GitHubItself = Arc<Mutex<There>>;

    async fn answer(
        State(there): State<GitHubItself>,
        method: Method,
        Path(path): Path<String>,
        Query(asked): Query<HashMap<String, String>>,
        headers: HeaderMap,
        body: String,
    ) -> Response {
        let mut there = there.lock().unwrap();
        if let Some((status, seconds)) = there.refuses.take() {
            return (status, [("retry-after", seconds)]).into_response();
        }
        let token = headers["authorization"].to_str().unwrap().strip_prefix("Bearer ").unwrap();
        let body: Value = serde_json::from_str(&body).unwrap_or_default();
        let parts: Vec<&str> = path.split('/').collect();
        match (method.as_str(), parts.as_slice()) {
            ("GET", ["app"])
            | ("GET", ["repos", _, _, "installation"])
            | ("POST", ["app", "installations", "7", "access_tokens"]) => {
                let (signed, proof) = token.rsplit_once('.').unwrap();
                let key = signature::UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA256, &there.public_key);
                key.verify(signed.as_bytes(), &BASE64_URL_SAFE_NO_PAD.decode(proof).unwrap()).expect("signed with our key");
                let name = body["repositories"][0].as_str().unwrap_or_default();
                let id = there.repositories.iter().position(|known| known == name).unwrap_or_else(|| {
                    there.repositories.push(name.into());
                    there.repositories.len() - 1
                });
                Json(json!({ "id": 7, "slug": "say-so", "token": "for-an-hour", "repositories": [{ "id": id }] })).into_response()
            }
            _ if token != "for-an-hour" => StatusCode::UNAUTHORIZED.into_response(),
            ("GET", ["repos", _, name, "issues"]) => {
                let (page, size): (usize, usize) = (asked["page"].parse().unwrap(), asked["per_page"].parse().unwrap());
                if there.fails_at.take_if(|at| *at == page).is_some() {
                    return StatusCode::BAD_GATEWAY.into_response();
                }
                Json(
                    there
                        .issues
                        .iter()
                        .filter(|issue| issue["in"] == *name)
                        .skip((page - 1) * size)
                        .take(size)
                        .cloned()
                        .collect::<Vec<_>>(),
                )
                .into_response()
            }
            ("POST", ["repos", _, name, "issues"]) => {
                there.writes += 1;
                if let Some((receiver, id)) = there.deletes.take() {
                    let deleting = std::thread::spawn(move || receiver.forget(&id).unwrap());
                    sleep(Duration::from_millis(200));
                    there.deleting_waited = !deleting.is_finished();
                }
                let number = there.issues.len() + 1;
                let mut issue = json!({ "in": name, "number": number, "user": { "login": "say-so[bot]" }, "state": "open", "closed_at": null,
                            "created_at": format!("{}T10:00:00Z", there.today) });
                issue.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
                there.issues.push(issue.clone());
                if std::mem::take(&mut there.loses_answer) {
                    return StatusCode::BAD_GATEWAY.into_response();
                }
                (StatusCode::CREATED, Json(issue)).into_response()
            }
            ("PATCH", ["repos", _, _, "issues", number]) => {
                there.writes += 1;
                let issue = &mut there.issues[number.parse::<usize>().unwrap() - 1];
                if issue["gone"] == true {
                    return StatusCode::GONE.into_response();
                }
                issue.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
                if body["state"] == "open" {
                    issue["closed_at"] = Value::Null;
                }
                Json(issue.clone()).into_response()
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }

    struct Trial {
        there: GitHubItself,
        receiver: Arc<Receiver>,
        bridge: Bridge,
        settings: Box<dyn Fn() -> GitHub>,
        /// Whose reports come in
        app: &'static str,
        reports: usize,
    }

    impl Trial {
        fn new() -> Trial {
            let key = KeyPair::generate(KeySize::Rsa2048).unwrap();
            let there = GitHubItself::default();
            there.lock().unwrap().today = "2026-12-28";
            there.lock().unwrap().public_key = key.public_key().as_ref().to_vec();
            let (tell, told) = std::sync::mpsc::channel();
            let router = Router::new().route("/{*path}", any(answer)).with_state(there.clone());
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    tell.send(listener.local_addr().unwrap()).unwrap();
                    axum::serve(listener, router).await.unwrap();
                })
            });
            let api = format!("http://{}", told.recv().unwrap());
            let der: aws_lc_rs::encoding::Pkcs8V1Der = key.as_der().unwrap();
            let key = base64::prelude::BASE64_STANDARD.encode(der.as_ref());
            let settings = Box::new(move || GitHub {
                app: "Iv1.test".into(),
                key: format!("-----BEGIN PRIVATE KEY-----\n{key}\n-----END PRIVATE KEY-----"),
                issues: vec![("example".into(), "me/example".into())],
                api: api.clone(),
            });
            let receiver = Receiver::new(Store::in_memory(), || NOW.date());
            receiver.store().announce("example", "1.4.0", &[], NOW.unix_timestamp() - 9000).unwrap();
            let bridge = Self::bridge(settings());
            Trial { there, receiver, bridge, settings, app: "example", reports: 0 }
        }

        fn bridge(settings: GitHub) -> Bridge {
            let agent = Agent::config_builder().http_status_as_error(false).max_redirects(0).build().new_agent();
            Bridge { pause: Duration::ZERO, ..Bridge::new(agent, settings).unwrap() }
        }

        /// A report that found its problem
        fn report(&mut self, problem: &str, version: &str) {
            self.reports += 1;
            let id = format!("{:032x}", self.reports);
            let body = json!({ "system": "android", "device": "SM-S908B", "note": "call me at 555-0100" }).to_string();
            let mut store = self.receiver.store();
            let sql = "insert into reports(id, day, app, version, kind, body) values(?, '2026-12-28', ?, ?, 'fault', ?)";
            store.db.execute(sql, [&id, self.app, version, &body]).unwrap();
            let found = Problem {
                id: problem.into(),
                title: format!("fault in {problem}"),
                named: true,
                stack: format!("{problem} (lib.rs:1)"),
            };
            store.found(&id, &found, "[]").unwrap();
        }

        /// What a person wrote
        fn write(&mut self, day: &str, note: &str) -> String {
            self.reports += 1;
            let id = format!("{:032x}", self.reports);
            let body = json!({ "system": "ios", "system_version": "call me", "device": "iPhone15,4", "note": note }).to_string();
            let sql = "insert into reports(id, day, app, version, kind, body) values(?, ?, ?, '1.4.0', 'problem', ?)";
            self.receiver.store().db.execute(sql, [&id, day, self.app, &body]).unwrap();
            id
        }

        /// As after a restart
        fn restart(&mut self) {
            self.bridge = Self::bridge((self.settings)());
        }

        /// The report that the dashboard shows for an issue
        fn find(&self, issue: i64) -> Option<String> {
            match told(&self.receiver.store().db, "me/example", issue).unwrap() {
                Told::Here(id) => Some(id),
                _ => None,
            }
        }

        fn round(&mut self, now: OffsetDateTime) -> Result<(), String> {
            self.bridge.round(&self.receiver, now)
        }

        fn close(&self, number: usize, at: &str, why: &str) {
            let mut there = self.there.lock().unwrap();
            let issue = there.issues[number - 1].as_object_mut().unwrap();
            issue.extend(json!({ "state": "closed", "closed_at": at, "state_reason": why }).as_object().unwrap().clone());
        }

        fn issue(&self, number: usize) -> Value {
            self.there.lock().unwrap().issues[number - 1].clone()
        }

        fn writes(&self) -> usize {
            std::mem::take(&mut self.there.lock().unwrap().writes)
        }
    }

    #[test]
    fn an_issue_has_counts_and_none_of_the_senders_words() {
        let mut trial = Trial::new();
        trial.report("example::crash", "1.4.0");
        trial.round(NOW).unwrap();
        let issue = trial.issue(1);
        assert_eq!(issue["title"], "fault in example::crash");
        let text = issue["body"].as_str().unwrap();
        assert!(text.contains("**1 report**, 1 with a note") && text.contains("| 1.4.0 | android: 1 |"), "{text}");
        assert!(!text.contains("555") && !text.contains("SM-") && !text.contains("00000000"), "{text}");

        trial.report("example::crash", "1.4.0");
        trial.round(NOW + HOUR / 2).unwrap();
        assert_eq!(trial.writes(), 1, "counts change once an hour");
        trial.round(NOW + HOUR).unwrap();
        trial.round(NOW + HOUR * 3).unwrap();
        assert_eq!(trial.writes(), 1, "and only if there is something new");
        assert!(trial.issue(1)["body"].as_str().unwrap().contains("**2 reports**"));
    }

    #[test]
    fn only_a_version_announced_after_closing_opens_an_issue_again() {
        let mut trial = Trial::new();
        trial.report("example::crash", "1.4.0");
        trial.round(NOW).unwrap();
        trial.close(1, "2026-12-28T11:00:00Z", "completed");
        trial.report("example::crash", "1.4.0");
        trial.round(NOW + HOUR * 3).unwrap();
        assert_eq!(trial.issue(1)["state"], "closed", "people still have the old version");

        let later: OffsetDateTime = NOW + HOUR * 4;
        trial.receiver.store().announce("example", "1.4.1", &[], later.unix_timestamp()).unwrap();
        trial.report("example::crash", "1.4.1");
        trial.close(1, "2026-12-28T11:00:00Z", "not_planned");
        trial.round(NOW + HOUR * 5).unwrap();
        assert_eq!(trial.issue(1)["state"], "closed", "nobody wants to fix it");

        trial.close(1, "2026-12-28T11:00:00Z", "completed");
        trial.round(NOW + HOUR * 6).unwrap();
        assert_eq!(trial.issue(1)["state"], "open");
        assert!(trial.issue(1)["body"].as_str().unwrap().contains("| 1.4.1 | android: 1 |\n| 1.4.0 | android: 2 |"));

        trial.close(1, "2026-12-28T17:00:00Z", "completed");
        trial.round(NOW + HOUR * 8).unwrap();
        assert_eq!(trial.issue(1)["state"], "closed", "closed again, after that version");
    }

    #[test]
    fn at_most_ten_new_ones_a_day_the_most_reported_first() {
        let mut trial = Trial::new();
        for i in 0..12 {
            trial.report(&format!("example::crash{i}"), "1.4.0");
        }
        trial.report("example::crash11", "1.4.0");
        trial.round(NOW).unwrap();
        trial.round(NOW + HOUR).unwrap();
        assert_eq!(trial.writes(), 10);
        assert_eq!(trial.issue(1)["title"], "fault in example::crash11");
        trial.there.lock().unwrap().today = "2026-12-29";
        trial.round(NOW + HOUR * 24).unwrap();
        assert_eq!(trial.writes(), 2);
    }

    #[test]
    fn a_flood_of_either_kind_leaves_room_for_the_other() {
        let mut trial = Trial::new();
        for i in 0..30 {
            trial.report(&format!("example::crash{i}"), "1.4.0");
        }
        (0..7).for_each(|_| _ = trial.write("2026-12-28", "Hi"));
        trial.round(NOW).unwrap();
        assert_eq!(trial.writes(), 10);

        let written = |trial: &Trial, day: &str| trial.receiver.store().opened("example", day).unwrap().written;
        let tomorrow = NOW + HOUR * 24;
        trial.there.lock().unwrap().today = "2026-12-29";
        trial.round(tomorrow).unwrap();
        assert_eq!((trial.writes(), written(&trial, "2026-12-29")), (10, 5));
        // Without memory of them there is no room for more on that day
        trial.receiver.store().db.execute("delete from issues", []).unwrap();
        trial.restart();
        trial.round(tomorrow + HOUR).unwrap();
        assert_eq!((trial.writes(), written(&trial, "2026-12-29")), (0, 10), "only their texts say which were written");
    }

    #[test]
    fn an_issue_about_what_someone_wrote_has_nothing_of_it() {
        let mut trial = Trial::new();
        let id = trial.write("2026-12-27", "I am Jane, me@example.org");
        trial.round(NOW - HOUR * 11).unwrap();
        assert_eq!(trial.writes(), 0, "at 23:00 of that day it would tell the hour");
        trial.round(NOW).unwrap();
        trial.round(NOW + HOUR * 2).unwrap();
        assert_eq!(trial.writes(), 1);
        let issue = trial.issue(1);
        assert_eq!(issue["title"], "Someone had a problem with 1.4.0 on ios");
        let sql = "select mark from reports";
        let mark: String = trial.receiver.store().db.query_row(sql, [], |row| row.get(0)).unwrap();
        // The whole text, as every word of it is public
        assert_eq!(
            issue["body"],
            format!(
                "Someone reported a problem with 1.4.0 on ios. It came in on 2026-12-27.\n\n\
                 What they wrote isn't here, because only we read it. We find it by the number of this issue.\n\n\
                 <!-- say-so example written {mark} -->"
            )
        );
        assert_eq!(trial.find(1), Some(id.clone()));
        let shown = crate::numbers::report(&trial.receiver.store().db, &id).unwrap().unwrap().report;
        assert_eq!(shown.issue.as_deref(), Some("me/example/issues/1"));
    }

    #[test]
    fn an_issue_never_leads_to_what_someone_else_wrote() {
        let mut trial = Trial::new();
        let first = trial.write("2026-12-27", "one");
        trial.round(NOW).unwrap();
        assert!(trial.receiver.forget(&first).unwrap());
        let second = trial.write("2026-12-27", "two");
        trial.round(NOW).unwrap();
        assert_eq!((trial.find(1), trial.find(2)), (None, Some(second.clone())));
        assert_eq!(trial.writes(), 2, "the issue of a deleted one stays");

        // A restored backup that has the report but not its issue
        trial.receiver.store().db.execute("delete from issues", []).unwrap();
        trial.restart();
        trial.round(NOW).unwrap();
        assert_eq!((trial.writes(), trial.find(2)), (0, Some(second)));

        // One from before all this, after someone cleaned up the issues' texts
        trial.receiver.store().db.execute_batch("delete from issues; delete from reports").unwrap();
        trial.there.lock().unwrap().issues.iter_mut().for_each(|issue| issue["body"] = "".into());
        trial.restart();
        let third = trial.write("2026-12-27", "three");
        trial.round(NOW).unwrap();
        assert_eq!((trial.find(1), trial.find(2), trial.find(3)), (None, None, Some(third)));
    }

    #[test]
    fn two_apps_can_share_a_repository() {
        let mut trial = Trial::new();
        trial.bridge.settings.issues.push(("other".into(), "me/example".into()));
        let ours: Vec<String> = (0..7).map(|_| trial.write("2026-12-27", "Hi")).collect();
        trial.app = "other";
        let others: Vec<String> = (0..7).map(|_| trial.write("2026-12-27", "Hi")).collect();
        trial.round(NOW).unwrap();
        trial.round(NOW + HOUR).unwrap();
        assert_eq!(trial.writes(), 10, "5 for each");
        assert_eq!((trial.find(1), trial.find(6)), (Some(ours[0].clone()), Some(others[0].clone())));
    }

    #[test]
    fn issues_count_for_the_day_on_which_github_opened_them() {
        let mut trial = Trial::new();
        for i in 0..30 {
            trial.report(&format!("example::crash{i}"), "1.4.0");
        }
        (0..7).for_each(|_| _ = trial.write("2026-12-28", "Hi"));
        // A round that began before midnight, and all of it came after
        trial.there.lock().unwrap().today = "2026-12-29";
        trial.round(datetime!(2026-12-28 23:59:59 UTC)).unwrap();
        trial.round(datetime!(2026-12-29 00:05 UTC)).unwrap();
        assert_eq!(trial.writes(), 10);
        assert_eq!(trial.receiver.store().opened("example", "2026-12-29").unwrap().written, 5);
    }

    #[test]
    fn midnight_while_the_written_ones_are_opened_leaves_them_their_share() {
        let mut trial = Trial::new();
        for i in 0..30 {
            trial.report(&format!("example::crash{i}"), "1.4.0");
        }
        trial.write("2026-12-27", "Hi");
        (0..7).for_each(|_| _ = trial.write("2026-12-28", "Hi"));
        trial.there.lock().unwrap().today = "2026-12-29";
        trial.round(datetime!(2026-12-28 23:59:59 UTC)).unwrap();
        assert_eq!((trial.writes(), trial.receiver.store().opened("example", "2026-12-29").unwrap().written), (10, 5));
    }

    #[test]
    fn what_was_deleted_gets_no_issue_any_more() {
        let mut trial = Trial::new();
        trial.write("2026-12-27", "one");
        let second = trial.write("2026-12-27", "two");
        trial.bridge.pause = Duration::from_millis(300); // In which the deletion gets its turn
        trial.there.lock().unwrap().deletes = Some((trial.receiver.clone(), second));
        trial.round(NOW).unwrap();
        assert_eq!(trial.writes(), 1);
        assert!(trial.there.lock().unwrap().deleting_waited, "or it could be the one that is on its way");
    }

    #[test]
    fn a_problem_goes_with_its_last_report_also_if_another_apps_issue_names_it() {
        let mut trial = Trial::new();
        trial.report("other::crash", "1.4.0");
        let store = trial.receiver.store();
        store.db.execute("update problems set app = 'other'", []).unwrap();
        store.issue_opened(1, 1, "example", "other::crash", "", "2026-12-28", 0).unwrap();
        drop(store);
        assert!(trial.receiver.forget("00000000000000000000000000000001").unwrap());
        assert!(trial.receiver.store().without_issue("other", 1).unwrap().is_none());
    }

    #[test]
    fn a_copied_mark_leads_nowhere_rather_than_to_someone_elses_words() {
        let mut trial = Trial::new();
        let first = trial.write("2026-12-27", "one");
        let second = trial.write("2026-12-27", "two");
        trial.round(NOW).unwrap();
        let copy = trial.issue(2)["body"].clone();
        trial.there.lock().unwrap().issues[0]["body"] = copy;
        trial.restart();
        trial.round(NOW).unwrap();
        assert_eq!((trial.find(1), trial.find(2)), (Some(first.clone()), Some(second)), "we know better");
        // A restored backup doesn't
        trial.receiver.store().db.execute("delete from issues", []).unwrap();
        trial.restart();
        trial.round(NOW).unwrap();
        assert_eq!((trial.find(1), trial.find(2), trial.find(3)), (None, None, Some(first)));
    }

    #[test]
    fn an_issue_has_one_report_also_if_its_text_names_another() {
        let mut trial = Trial::new();
        let first = trial.write("2026-12-27", "one");
        let second = trial.write("2026-12-27", "two");
        trial.round(NOW).unwrap();
        // The backup knows the first issue only, whose text now says it is about the second report
        trial.receiver.store().db.execute("delete from issues where number = 2", []).unwrap();
        {
            let mut there = trial.there.lock().unwrap();
            there.issues[0]["body"] = there.issues[1]["body"].clone();
            there.issues[1]["body"] = "".into();
        }
        trial.restart();
        trial.round(NOW).unwrap();
        assert_eq!((trial.find(1), trial.find(2), trial.find(3)), (Some(first), None, Some(second)));
    }

    #[test]
    fn a_repository_that_was_made_anew_counts_from_one_again() {
        let mut trial = Trial::new();
        trial.write("2026-12-26", "one");
        trial.round(NOW).unwrap();
        trial.writes();
        let second = trial.write("2026-12-27", "two");
        {
            let mut there = trial.there.lock().unwrap();
            there.issues.clear();
            there.repositories.clear();
            there.repositories.push("another".into());
            there.loses_answer = true;
        }
        trial.round(NOW).unwrap_err();
        assert_eq!(trial.find(1), None, "not the first report, which had this number in the old one");
        trial.round(NOW).unwrap();
        assert_eq!(trial.find(1), Some(second));
        assert_eq!(trial.writes(), 1, "the first one had its issue");
    }

    #[test]
    fn a_repository_can_get_another_name() {
        let mut trial = Trial::new();
        let id = trial.write("2026-12-27", "Hi");
        trial.round(NOW).unwrap();
        trial.receiver.store().db.execute("update repositories set name = 'me/before'", []).unwrap();
        trial.round(NOW).unwrap();
        assert_eq!(trial.find(1), Some(id));
        assert!(matches!(told(&trial.receiver.store().db, "me/before", 1).unwrap(), Told::Unknown));
    }

    #[test]
    fn an_issue_counts_for_its_day_whatever_its_text_says_now() {
        for text in ["", "another written one", "a crash", "<!-- say-so other written 0123456789abcdef -->"] {
            let mut trial = Trial::new();
            (0..7).for_each(|_| _ = trial.write("2026-12-27", "Hi"));
            (0..7).for_each(|i| trial.report(&format!("example::crash{i}"), "1.4.0"));
            trial.round(NOW).unwrap();
            assert_eq!(trial.writes(), 10);
            let now = match text {
                "another written one" => trial.issue(2)["body"].clone(),
                "a crash" => trial.issue(10)["body"].clone(),
                _ => text.into(),
            };
            trial.there.lock().unwrap().issues[0]["body"] = now;
            trial.receiver.store().db.execute("delete from issues", []).unwrap();
            trial.restart();
            trial.round(NOW).unwrap();
            assert_eq!(trial.writes(), 0, "{text}");
        }
    }

    #[test]
    fn a_repository_that_was_read_in_part_leads_nowhere_yet() {
        let mut trial = Trial::new();
        trial.write("2026-12-27", "Hi");
        trial.round(NOW).unwrap();
        // The first of 101 has the mark of the last
        {
            let mut there = trial.there.lock().unwrap();
            let ours = there.issues[0].clone();
            there.issues = (1..=PAGE + 1)
                .map(|number| {
                    let mut issue = ours.clone();
                    issue["number"] = number.into();
                    if !(number == 1 || number == PAGE + 1) {
                        issue["body"] = "".into();
                    }
                    issue
                })
                .collect();
            there.fails_at = Some(2);
        }
        trial.receiver.store().db.execute("delete from issues", []).unwrap();
        trial.restart();
        trial.round(NOW).unwrap_err();
        assert_eq!(trial.find(1), None);
        trial.round(NOW).unwrap();
        assert_eq!((trial.find(1), trial.find(101)), (None, None));
    }

    #[test]
    fn a_line_from_another_repository_leads_nowhere() {
        let mut trial = Trial::new();
        trial.bridge.settings.issues.push(("other".into(), "me/other".into()));
        trial.write("2026-12-27", "one");
        trial.app = "other";
        trial.write("2026-12-27", "two");
        trial.round(NOW).unwrap();
        {
            let mut there = trial.there.lock().unwrap();
            there.issues[0]["body"] = there.issues[1]["body"].clone();
            there.issues[1]["in"] = "unreadable".into();
        }
        trial.receiver.store().db.execute("delete from issues", []).unwrap();
        let settings = trial.bridge.settings.issues.clone();
        trial.restart();
        trial.bridge.settings.issues = settings;
        trial.round(NOW).unwrap();
        assert_eq!(trial.find(1), None);
    }

    #[test]
    fn a_line_that_names_what_another_app_has_leads_nowhere() {
        for (theirs_at, readable) in [("me/other", true), ("me/other", false), ("me/example", false)] {
            let mut trial = Trial::new();
            trial.bridge.settings.issues.push(("other".into(), theirs_at.into()));
            trial.report("example::crash", "1.4.0");
            trial.write("2026-12-27", "one");
            trial.app = "other";
            trial.report("other::crash", "1.4.0");
            let second = trial.write("2026-12-27", "two");
            trial.round(NOW).unwrap();
            // Our own app's name, but what the other app's issue is about
            {
                let mut there = trial.there.lock().unwrap();
                for (from, to) in [(2, 0), (3, 1)] {
                    let line = there.issues[from]["body"].as_str().unwrap().replace("<!-- say-so other ", "<!-- say-so example ");
                    assert!(line.contains("<!-- say-so example "));
                    there.issues[to]["body"] = line.into();
                    if !readable {
                        there.issues[from]["in"] = "unreadable".into();
                    }
                }
            }
            trial.receiver.store().db.execute("delete from issues", []).unwrap();
            let settings = trial.bridge.settings.issues.clone();
            trial.restart();
            trial.bridge.settings.issues = settings;
            trial.round(NOW).unwrap();
            assert_eq!((trial.find(1), trial.find(2)), (None, None));
            // The other app's own are not in doubt because of that, and where they are gone it gets new ones
            let store = trial.receiver.store();
            let theirs = |about: &str| {
                let sql = "select count(*) from known_issues where repository = ?2 and app = 'other' and about like ?1";
                store.db.query_row(sql, [about, theirs_at], |row| row.get::<_, i64>(0)).unwrap()
            };
            let written: String =
                store.db.query_row("select mark from reports where id = ?", [second], |row| row.get(0)).unwrap();
            assert_eq!(
                (theirs("written %"), theirs(&format!("written {written}")), theirs("%")),
                (1, 1, 2),
                "{theirs_at} {readable}"
            );
        }
    }

    #[test]
    fn a_repository_has_one_name_in_any_spelling() {
        let mut trial = Trial::new();
        trial.write("2026-12-27", "Hi");
        trial.round(NOW).unwrap();
        trial.receiver.store().repository_is(99, "Me/Example").unwrap();
        assert_eq!(trial.find(1), None, "that one is gone");
    }

    #[test]
    fn an_app_that_moves_to_another_repository_leaves_its_issues_alone() {
        let mut trial = Trial::new();
        trial.bridge.settings.issues.push(("other".into(), "me/example".into()));
        trial.write("2026-12-27", "Hi");
        trial.report("example::crash", "1.4.0");
        trial.round(NOW).unwrap();
        assert_eq!(trial.writes(), 2);
        trial.bridge.settings.issues[0].1 = "me/other".into();
        trial.report("example::crash", "1.4.0");
        trial.round(NOW + HOUR * 2).unwrap();
        assert_eq!(trial.writes(), 1, "the crash is still there, so it has an issue in the new one too");
        assert_eq!((&trial.issue(3)["in"], &trial.issue(3)["title"]), (&json!("other"), &json!("fault in example::crash")));
    }

    #[test]
    fn the_changes_of_one_repository_leave_room_for_the_next() {
        let mut trial = Trial::new();
        trial.bridge.settings.issues.push(("other".into(), "me/other".into()));
        let everything = |trial: &mut Trial| {
            trial.app = "example";
            (0..40).for_each(|i| trial.report(&format!("example::crash{i}"), "1.4.0"));
            trial.app = "other";
            trial.report("other::crash", "1.4.0");
        };
        everything(&mut trial);
        for (i, day) in ["2026-12-28", "2026-12-29", "2026-12-30", "2026-12-31"].into_iter().enumerate() {
            trial.there.lock().unwrap().today = day;
            trial.round(NOW + HOUR * 24 * i as i32).unwrap();
        }
        assert_eq!(trial.writes(), 41);

        everything(&mut trial);
        trial.write("2026-12-27", "Hi");
        trial.round(NOW + HOUR * 24 * 3 + HOUR * 2).unwrap();
        assert_eq!(trial.writes(), MOST_CHANGES_A_ROUND);
        assert_eq!(trial.issue(42)["title"], "Someone had a problem with 1.4.0 on ios", "new ones come before any change");
        // By then the first repository has more than a round's changes again
        everything(&mut trial);
        trial.round(NOW + HOUR * 24 * 3 + HOUR * 4).unwrap();
        assert_eq!(trial.writes(), MOST_CHANGES_A_ROUND);
        let changed =
            trial.there.lock().unwrap().issues.iter().filter(|issue| issue["in"] == "other").cloned().collect::<Vec<_>>();
        assert!(changed[0]["body"].as_str().unwrap().contains("**3 reports**"));
    }

    #[test]
    fn an_issue_that_was_opened_without_an_answer_is_found_again() {
        let mut trial = Trial::new();
        let id = trial.write("2026-12-27", "Hi");
        trial.there.lock().unwrap().loses_answer = true;
        assert!(trial.round(NOW).unwrap_err().contains("me/example"));
        trial.round(NOW).unwrap();
        assert_eq!(trial.writes(), 1);
        assert_eq!(trial.find(1), Some(id));
    }

    #[test]
    fn a_release_that_was_lost_can_come_back_with_its_day() {
        let mut trial = Trial::new();
        trial.report("example::crash", "1.4.0");
        trial.round(NOW).unwrap();
        trial.close(1, "2026-12-29T11:00:00Z", "completed");
        // 1.4.1 was released before that, but the restored backup is older
        trial.receiver.announce("example", "1.4.1", &[], Some(datetime!(2026-12-29 10:59 UTC))).unwrap();
        trial.report("example::crash", "1.4.1");
        trial.round(NOW + HOUR * 30).unwrap();
        assert_eq!(trial.issue(1)["state"], "closed");
        // 1.4.2 after that, on the same day
        trial.receiver.announce("example", "1.4.2", &[], Some(datetime!(2026-12-29 11:01 UTC))).unwrap();
        trial.report("example::crash", "1.4.2");
        trial.round(NOW + HOUR * 32).unwrap();
        assert_eq!(trial.issue(1)["state"], "open");
    }

    #[test]
    fn ours_are_known_again_and_a_strangers_copy_is_not() {
        let mut trial = Trial::new();
        let copy = json!({ "in": "example", "number": 1, "user": { "login": "stranger" }, "state": "open", "created_at": "2026-12-28T09:00:00Z", "body": mark("example", "example::crash") });
        trial.there.lock().unwrap().issues.push(copy);
        trial.report("example::crash", "1.4.0");
        trial.round(NOW).unwrap();
        assert_eq!(trial.issue(2)["title"], "fault in example::crash");
        // As after an older backup
        trial.receiver.store().db.execute("delete from issues", []).unwrap();
        trial.bridge = Trial::bridge((trial.settings)());
        trial.round(NOW + HOUR).unwrap();
        assert_eq!(trial.there.lock().unwrap().issues.len(), 2);
    }

    #[test]
    fn a_deleted_issue_is_left_alone() {
        let mut trial = Trial::new();
        trial.report("example::crash", "1.4.0");
        trial.round(NOW).unwrap();
        trial.there.lock().unwrap().issues[0]["gone"] = true.into();
        trial.report("example::crash", "1.4.0");
        // It is still listed here, so this is about the try to change it
        trial.round(NOW + HOUR * 2).unwrap();
        assert_eq!(trial.there.lock().unwrap().issues.len(), 1);
    }

    #[test]
    fn a_pause_that_github_asks_for_is_kept() {
        let mut trial = Trial::new();
        trial.report("example::crash", "1.4.0");
        trial.there.lock().unwrap().refuses = Some((StatusCode::FORBIDDEN, "600"));
        assert!(trial.round(NOW).is_err());
        // The pause counts from the real time
        assert!(trial.round(OffsetDateTime::now_utc()).unwrap_err().contains("pause"));
        assert_eq!(trial.writes(), 0);
        trial.round(OffsetDateTime::now_utc() + HOUR).unwrap();
        assert_eq!(trial.writes(), 1);
    }
}
