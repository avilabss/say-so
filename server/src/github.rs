//! Keeps the issues on GitHub as the problems are. Every round compares all of them, so a missed one does no harm.
use crate::messages::DAY;
use crate::numbers::all_apps;
use crate::problems::Known;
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

/// For each app and day, in all its repositories together, since invented reports can point at real functions
const MOST_NEW_A_DAY: i64 = 10;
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
    read: HashMap<String, i64>,
    /// Repositories that may have issues of ours which we don't know. Until they are read, their apps get no new ones anywhere
    unsure: BTreeSet<String>,
    /// GitHub asked to be left alone until then
    not_before: i64,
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
struct Repository {
    private: bool,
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
        let unsure = repositories(&settings);
        Ok(Bridge { agent, settings, key, pause: PAUSE, author: None, read: HashMap::new(), unsure, not_before: 0 })
    }

    /// Everything once. Says what didn't work.
    pub fn round(&mut self, receiver: &Receiver, now: OffsetDateTime) -> Result<(), String> {
        let seconds = now.unix_timestamp();
        if seconds < self.not_before {
            return Err(format!("GitHub asked for a pause of {} more seconds", self.not_before - seconds));
        }
        let mut troubles = vec![];
        let mut changes = MOST_CHANGES_A_ROUND;
        // All are read before anything is written, as an app's ten new issues a day are for all its repositories together
        let mut tokens = vec![];
        let all = repositories(&self.settings);
        for repository in &all {
            match self.catch_up(receiver, repository, now) {
                Ok(token) => tokens.push((repository, token)),
                Err(trouble) => {
                    if matches!(trouble, Trouble::Gone) {
                        self.unsure.remove(repository);
                    }
                    if self.note(trouble, repository, &mut troubles) {
                        return Err(troubles.join("; "));
                    }
                }
            }
        }
        for (repository, token) in tokens {
            if let Err(trouble) = self.tell(receiver, repository, token, now, &mut changes) {
                self.unsure.insert(repository.clone()); // An issue may be there although no answer came
                if self.note(trouble, repository, &mut troubles) {
                    break;
                }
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

    /// Learns what happened in a repository since the last time. Gives the token to write there.
    fn catch_up(&mut self, receiver: &Receiver, repository: &str, now: OffsetDateTime) -> Result<String, Trouble> {
        let us = self.sign(now)?;
        let author = match &self.author {
            Some(author) => author.clone(),
            None => {
                let ourselves: Ourselves = self.get(&us, "app")?;
                self.author.insert(format!("{}[bot]", ourselves.slug)).clone()
            }
        };
        let at: Numbered = self.get(&us, &format!("repos/{repository}/installation"))?;
        // For this repository and an hour, with no more rights than needed
        let (_, name) = repository.split_once('/').expect("the settings are checked");
        let limits = json!({ "repositories": [name], "permissions": { "issues": "write" } });
        let token: Token = self.post(&us, &format!("app/installations/{}/access_tokens", at.id), &limits)?;

        let since = self.read.get(repository).copied().unwrap_or(0);
        self.read_issues(receiver, repository, &token.token, &author, since, now.unix_timestamp())?;
        // A minute less, as their clock and ours can differ
        self.read.insert(repository.into(), now.unix_timestamp() - 60);
        self.unsure.remove(repository);
        Ok(token.token)
    }

    /// Brings the issues of a repository up to date.
    fn tell(
        &self,
        receiver: &Receiver,
        repository: &str,
        token: String,
        now: OffsetDateTime,
        changes: &mut usize,
    ) -> Result<(), Trouble> {
        let today = now.date().format(DAY)?;
        let mut visit = Visit { bridge: self, receiver, repository, token, now: now.unix_timestamp(), today, changes };
        for (app, _) in self.settings.issues.iter().filter(|(_, known)| known == repository) {
            visit.write_changes(app)?;
            visit.open_new(app)?;
        }
        if self.settings.written.as_deref() == Some(repository) {
            visit.tell_of_written()?;
        }
        Ok(())
    }

    /// Learns which issues were closed or opened, and finds those that we opened but don't remember. So this also puts right what
    /// a restored backup doesn't know: `since` is then the beginning.
    fn read_issues(
        &self,
        receiver: &Receiver,
        repository: &str,
        token: &str,
        author: &str,
        since: i64,
        now: i64,
    ) -> Result<(), Trouble> {
        let since = OffsetDateTime::from_unix_timestamp(since)?.format(&Rfc3339)?;
        for page in 1.. {
            let address = format!(
                "repos/{repository}/issues?state=all&sort=updated&direction=asc&since={since}&per_page={PAGE}&page={page}"
            );
            let listed: Vec<Listed> = self.get(token, &address)?;
            let store = receiver.store();
            for issue in &listed {
                // Anyone can write our mark into an issue of their own
                if issue.user.as_ref().is_none_or(|user| user.login != author) {
                    continue;
                }
                let body = issue.body.as_deref().unwrap_or_default();
                if let Some((app, about)) = marked(body) {
                    let day = OffsetDateTime::parse(&issue.created_at, &Rfc3339)?.date().format(DAY)?;
                    store.issue_opened(repository, about, app, issue.number, body, &day, now)?;
                }
                let closed = issue.closed_at.as_deref().map(|at| OffsetDateTime::parse(at, &Rfc3339)).transpose()?;
                let settled = matches!(issue.state_reason.as_deref(), Some("not_planned" | "duplicate"));
                store.issue_is(repository, issue.number, closed.map(OffsetDateTime::unix_timestamp), settled)?;
            }
            if listed.len() < PAGE {
                break;
            }
        }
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

fn repositories(settings: &GitHub) -> BTreeSet<String> {
    settings.issues.iter().map(|(_, repository)| repository.clone()).chain(settings.written.clone()).collect()
}

/// One repository in one round
struct Visit<'a> {
    bridge: &'a Bridge,
    receiver: &'a Receiver,
    repository: &'a str,
    token: String,
    now: i64,
    today: String,
    /// So many are left in this round
    changes: &'a mut usize,
}

impl Visit<'_> {
    fn write_changes(&mut self, app: &str) -> Result<(), Trouble> {
        let issues = self.receiver.store().issues(app, self.repository)?;
        for issue in issues {
            if *self.changes == 0 || issue.closed && !issue.came_back {
                continue;
            }
            let Some(problem) = self.receiver.store().problem(&issue.about)? else { continue };
            let text = body(&problem, &self.receiver.store().seen(&problem.id)?);
            if !issue.came_back && (text == issue.body || self.now - issue.written < SECONDS_BETWEEN_CHANGES) {
                continue;
            }
            let mut change = json!({ "body": text });
            if issue.came_back {
                change["state"] = "open".into();
            }
            *self.changes -= 1;
            match self.bridge.patch(&self.token, &format!("repos/{}/issues/{}", self.repository, issue.number), &change) {
                Ok(()) => self.receiver.store().issue_written(self.repository, &issue.about, &text, self.now)?,
                // Someone didn't want it, which is as good as "not planned"
                Err(Trouble::Gone) => self.receiver.store().issue_is(self.repository, issue.number, Some(self.now), true)?,
                Err(trouble) => return Err(trouble),
            }
        }
        Ok(())
    }

    fn open_new(&mut self, app: &str) -> Result<(), Trouble> {
        let left = self.left(app)?;
        let problems = self.receiver.store().without_issue(app, self.repository, left)?;
        for problem in problems {
            let text = body(&problem, &self.receiver.store().seen(&problem.id)?);
            self.open(app, &problem.id, &title(&problem.title), &text)?;
        }
        Ok(())
    }

    /// Not the words themselves: an issue keeps every earlier text, and an app can't delete one. So they could neither go after
    /// 90 days nor when someone asks.
    fn tell_of_written(&mut self) -> Result<(), Trouble> {
        // Asked every time, as someone may have made it public since
        let known: Repository = self.bridge.get(&self.token, &format!("repos/{}", self.repository))?;
        if !known.private {
            return Err(Trouble::Other("is public, so nothing is said there about what people wrote".into()));
        }
        let apps = all_apps(&self.receiver.store().db)?;
        for app in apps {
            let left = self.left(&app)?;
            let reports = self.receiver.store().unannounced(&app, self.repository, left)?;
            for (id, version, system) in reports {
                let title = format!("Someone wrote about {app} {version} on {system}");
                let link = self.bridge.settings.link.trim_end_matches('/');
                let mark = mark(&app, &id);
                let text =
                    format!("Read it on the dashboard: {link}/reports/{id}\n\nIt is deleted there after 90 days.\n\n{mark}");
                self.open(&app, &id, &title, &text)?;
            }
        }
        Ok(())
    }

    /// How many issues may still be opened
    fn left(&self, app: &str) -> Result<i64, Trouble> {
        let settings = &self.bridge.settings;
        let written = settings.written.iter();
        let mut all = settings.issues.iter().filter(|(known, _)| known == app).map(|(_, repository)| repository).chain(written);
        if all.any(|repository| self.bridge.unsure.contains(repository)) {
            return Ok(0);
        }
        let opened = self.receiver.store().opened(app, &self.today)?;
        Ok((MOST_NEW_A_DAY - opened).clamp(0, *self.changes as i64))
    }

    fn open(&mut self, app: &str, about: &str, title: &str, text: &str) -> Result<(), Trouble> {
        let issue = json!({ "title": title, "body": text });
        *self.changes -= 1;
        let opened: Opened = self.bridge.post(&self.token, &format!("repos/{}/issues", self.repository), &issue)?;
        self.receiver.store().issue_opened(self.repository, about, app, opened.number, text, &self.today, self.now)?;
        sleep(self.bridge.pause);
        Ok(())
    }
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

/// Hidden in each issue, to know it again after a crash or a restored backup
fn mark(app: &str, about: &str) -> String {
    format!("<!-- say-so {app} {about} -->")
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{names::Problem, store::Store};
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
        public_key: Vec<u8>,
        is_private: bool,
        /// The repository with this name
        is_broken: Option<&'static str>,
        /// Opens the next issue, but the answer gets lost
        loses_answer: bool,
        writes: usize,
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
                Json(json!({ "id": 7, "slug": "say-so", "token": "for-an-hour" })).into_response()
            }
            _ if token != "for-an-hour" => StatusCode::UNAUTHORIZED.into_response(),
            ("GET", ["repos", _, _]) => Json(json!({ "private": there.is_private })).into_response(),
            ("GET", ["repos", _, name, "issues"]) if there.is_broken == Some(*name) => StatusCode::BAD_GATEWAY.into_response(),
            ("GET", ["repos", _, name, "issues"]) => {
                let (page, size): (usize, usize) = (asked["page"].parse().unwrap(), asked["per_page"].parse().unwrap());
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
                let number = there.issues.len() + 1;
                let mut issue = json!({ "in": name, "number": number, "user": { "login": "say-so[bot]" }, "state": "open", "closed_at": null,
                            "created_at": "2026-12-28T10:00:00Z" });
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
        reports: usize,
    }

    impl Trial {
        fn new() -> Trial {
            let key = KeyPair::generate(KeySize::Rsa2048).unwrap();
            let there = GitHubItself::default();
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
                written: None,
                link: "http://10.0.0.1:8081".into(),
                api: api.clone(),
            });
            let receiver = Receiver::new(Store::in_memory(), || NOW.date());
            receiver.store().announce("example", "1.4.0", &[], NOW.unix_timestamp() - 9000).unwrap();
            let bridge = Self::bridge(settings());
            Trial { there, receiver, bridge, settings, reports: 0 }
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
            let sql = "insert into reports(id, day, app, version, kind, body) values(?, '2026-12-28', 'example', ?, 'fault', ?)";
            store.db.execute(sql, [&id, version, &body]).unwrap();
            let found = Problem {
                id: problem.into(),
                title: format!("fault in {problem}"),
                named: true,
                stack: format!("{problem} (lib.rs:1)"),
            };
            store.found(&id, &found, "[]").unwrap();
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
        trial.round(NOW + HOUR * 24).unwrap();
        assert_eq!(trial.writes(), 2);
    }

    #[test]
    fn the_ten_are_for_an_app_and_not_for_each_repository() {
        let mut trial = Trial::new();
        trial.bridge = Trial::bridge(GitHub { written: Some("me/private".into()), ..(trial.settings)() });
        trial.there.lock().unwrap().is_private = true;
        for i in 0..10 {
            trial.report(&format!("example::crash{i}"), "1.4.0");
        }
        let sql = "insert into reports(id, day, app, version, kind, body)
                   values('5f0c', '2026-12-28', 'example', '1.4.0', 'problem', '{\"system\":\"ios\",\"note\":\"Hi\"}')";
        trial.receiver.store().db.execute(sql, []).unwrap();
        trial.round(NOW).unwrap();
        assert_eq!(trial.writes(), 10);
        // Without memory of them, on the next day: these were opened yesterday
        trial.receiver.store().db.execute("delete from issues", []).unwrap();
        trial.bridge = Trial::bridge(GitHub { written: Some("me/private".into()), ..(trial.settings)() });
        trial.round(NOW + HOUR * 24).unwrap();
        assert_eq!(trial.receiver.store().opened("example", "2026-12-28").unwrap(), 10);
        assert_eq!(trial.writes(), 1, "the written one, for which there is room again");
    }

    #[test]
    fn all_repositories_are_read_before_an_issue_is_opened() {
        let mut trial = Trial::new();
        // This one comes later in the alphabet, and has ten from today that the restored backup doesn't know
        let settings = |trial: &Trial| GitHub { written: Some("me/private".into()), ..(trial.settings)() };
        trial.bridge = Trial::bridge(settings(&trial));
        trial.there.lock().unwrap().is_private = true;
        for i in 0..10 {
            let sql = "insert into reports(id, day, app, version, kind, body)
                       values(?, '2026-12-28', 'example', '1.4.0', 'problem', '{\"system\":\"ios\",\"note\":\"Hi\"}')";
            trial.receiver.store().db.execute(sql, [format!("5f0{i}")]).unwrap();
        }
        trial.round(NOW).unwrap();
        assert_eq!(trial.writes(), 10);
        trial.receiver.store().db.execute("delete from issues", []).unwrap();
        trial.report("example::crash", "1.4.0");
        trial.bridge = Trial::bridge(settings(&trial));
        trial.there.lock().unwrap().is_broken = Some("private");
        assert!(trial.round(NOW).unwrap_err().contains("me/private"));
        assert_eq!(trial.writes(), 0, "there may be ten already");
        trial.there.lock().unwrap().is_broken = None;
        trial.round(NOW).unwrap();
        assert_eq!(trial.writes(), 0, "there are ten already");

        // The next day, one is opened but nobody hears of it
        trial.receiver.store().db.execute("delete from issues where repository = 'me/private'", []).unwrap();
        trial.there.lock().unwrap().issues.clear();
        trial.there.lock().unwrap().loses_answer = true;
        assert!(trial.round(NOW).unwrap_err().contains("me/example"));
        assert_eq!(trial.writes(), 1, "none in the other repository until it is found");
        trial.round(NOW).unwrap();
        assert_eq!(trial.writes(), 9);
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
    fn what_people_wrote_is_only_told_of_and_only_in_private() {
        let mut trial = Trial::new();
        trial.bridge = Trial::bridge(GitHub { issues: vec![], written: Some("me/private".into()), ..(trial.settings)() });
        let sql = "insert into reports(id, day, app, version, kind, body)
                   values('5f0c', '2026-12-28', 'example', '1.4.0', 'problem', '{\"system\":\"ios\",\"note\":\"I am Jane\"}')";
        trial.receiver.store().db.execute(sql, []).unwrap();
        assert!(trial.round(NOW).unwrap_err().contains("is public"));
        assert_eq!(trial.writes(), 0);
        trial.there.lock().unwrap().is_private = true;
        trial.round(NOW).unwrap();
        trial.round(NOW).unwrap();
        assert_eq!(trial.writes(), 1);
        let issue = trial.issue(1).to_string();
        assert!(issue.contains("http://10.0.0.1:8081/reports/5f0c") && !issue.contains("Jane"), "{issue}");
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
