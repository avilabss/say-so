//! The private side: the numbers as a page, and where a release is announced. Has no login, so it must only be reachable
//! from a network you trust.
use crate::messages::{DAY, Report, Step, is_name, is_version};
use crate::names::{Named, Origin, line};
use crate::numbers::{
    Asked, Feature, Kept, NOTES_A_PAGE, Shown, Sum, Told, Used, all_apps, newest_of, report, repositories, told,
};
use crate::receive::Receiver;
use crate::store::OTHER;
use crate::symbols::{Symbols, Useless};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Json, Router, body::Body, http::StatusCode, http::header, routing::get, routing::put};
use http_body_util::BodyExt;
use maud::{DOCTYPE, Html, html};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{collections::BTreeMap, collections::HashMap, io::Write, path::PathBuf, sync::Arc};
use time::{Date, Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::Mutex;

const PERIODS: [(i64, &str); 3] = [(30, "30 days"), (90, "90 days"), (365, "Year")];

#[derive(Clone)]
struct Private {
    receiver: Arc<Receiver>,
    file: Arc<PathBuf>,
    symbols: Arc<Symbols>,
    uploads: Arc<AtomicU64>,
    /// Reading symbols takes much memory, so one file at a time
    reading: Arc<Mutex<()>>,
}

pub fn router(receiver: Arc<Receiver>, file: PathBuf, symbols: Arc<Symbols>, uploads: Arc<AtomicU64>) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/problems/{id}", get(problem_page))
        .route("/reports/{id}", get(report_page).delete(forget))
        .route("/issues", get(issue_page))
        .route("/releases/{app}/{version}", put(announce))
        .route("/symbols/{app}/{version}/{build}", put(add_symbols))
        .with_state(Private { receiver, file: Arc::new(file), symbols, uploads, reading: Default::default() })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    features: Vec<String>,
    /// For one that came out earlier, as after a restored backup that doesn't know it
    announced: Option<String>,
}

/// JSON on purpose: a web page that someone on the trusted network opens can't send that to here.
async fn announce(
    State(private): State<Private>,
    Path((app, version)): Path<(String, String)>,
    Json(release): Json<Release>,
) -> Response {
    if !is_name(&app) || !is_version(&version) || version == OTHER || !release.features.iter().all(|feature| is_name(feature)) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(at) = release.announced.map(|at| OffsetDateTime::parse(&at, &Rfc3339)).transpose() else {
        return (StatusCode::BAD_REQUEST, "announced is a time like 2026-12-28T10:30:00Z\n").into_response();
    };
    match private.receiver.announce(&app, &version, &release.features, at) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => broken(error),
    }
}

/// Takes the file as it is, `curl -T`. A web page can't send that to here either.
async fn add_symbols(
    State(private): State<Private>,
    Path((app, version, build)): Path<(String, String, String)>,
    mut body: Body,
) -> Response {
    if !is_name(&app) || !is_version(&version) || !is_version(&build) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let unwritten = |error: std::io::Error| {
        eprintln!("symbols: {error}");
        (StatusCode::INSUFFICIENT_STORAGE, error.to_string()).into_response()
    };
    let mut draft = match private.symbols.draft() {
        Ok(draft) => draft,
        Err(error) => return unwritten(error),
    };
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else { return StatusCode::BAD_REQUEST.into_response() };
        if let Some(Err(error)) = frame.data_ref().map(|part| draft.write_all(part)) {
            return unwritten(error);
        }
    }
    let _one_at_a_time = private.reading.lock().await;
    let symbols = private.symbols.clone();
    let added = tokio::task::spawn_blocking(move || symbols.add(draft.path(), &app, &version, &build));
    match added.await {
        Ok(Ok(added)) => {
            private.uploads.fetch_add(1, Ordering::Release);
            (StatusCode::CREATED, added.join("\n") + "\n").into_response()
        }
        Ok(Err(Useless::Broken(why))) => (StatusCode::UNPROCESSABLE_ENTITY, why + "\n").into_response(),
        Ok(Err(Useless::Disk(error))) => unwritten(error),
        // Readers of such old and large formats can stumble over a damaged file
        Err(_) => (StatusCode::UNPROCESSABLE_ENTITY, "the file can't be read\n").into_response(),
    }
}

/// For someone who tells us the number of their report. GlitchTip has its own copy: deploy/forget.sh does both.
async fn forget(State(private): State<Private>, Path(id): Path<String>) -> Response {
    // Deleted from GlitchTip by these too, where any other text would stop it
    if id.len() != 32 || !id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let forgotten = tokio::task::spawn_blocking(move || private.receiver.forget(&id));
    match forgotten.await.expect("deleting doesn't panic") {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => broken(error),
    }
}

#[derive(Deserialize)]
struct Choice {
    app: Option<String>,
    days: Option<i64>,
    /// So many of what people wrote are newer than this page
    notes: Option<usize>,
}

async fn page(State(private): State<Private>, Query(choice): Query<Choice>) -> Response {
    let troubles = private.receiver.troubles();
    drawn(private, move |db, symbols| {
        Ok(draw(db, symbols, &troubles, choice, OffsetDateTime::now_utc().date())?.into_response_page())
    })
    .await
}

async fn problem_page(State(private): State<Private>, Path(id): Path<String>) -> Response {
    drawn(private, move |db, _| {
        Ok(newest_of(db, &id)?
            .map_or(StatusCode::NOT_FOUND.into_response(), |id| Redirect::to(&format!("/reports/{id}")).into_response()))
    })
    .await
}

async fn report_page(State(private): State<Private>, Path(id): Path<String>) -> Response {
    drawn(private, move |db, symbols| {
        let gone = || (StatusCode::NOT_FOUND, "This report isn't here, or no longer.").into_response();
        Ok(report(db, &id)?.map_or_else(gone, |shown| draw_report(symbols, &shown).into_response_page()))
    })
    .await
}

#[derive(Deserialize)]
struct Asking {
    repository: String,
    number: i64,
}

/// From an issue, which can't have the dashboard's address, to its report
async fn issue_page(State(private): State<Private>, Query(Asking { repository, number }): Query<Asking>) -> Response {
    drawn(private, move |db, _| {
        Ok(match told(db, &repository, number)? {
            Told::Here(id) => Redirect::to(&format!("/reports/{id}")).into_response(),
            Told::Gone => (StatusCode::NOT_FOUND, draw_gone(&repository, number).into_response_page()).into_response(),
            Told::Unknown => (
                StatusCode::NOT_FOUND,
                format!(
                    "Say So can't tell what issue {number} in {repository} is about. It isn't one of its own, or its hidden line was removed or copied."
                ),
            )
                .into_response(),
        })
    })
    .await
}

/// Draws with a connection of its own, so that a long look at the numbers never holds up what comes in.
async fn drawn(
    private: Private,
    draw: impl FnOnce(&Connection, &Symbols) -> rusqlite::Result<Response> + Send + 'static,
) -> Response {
    let drawn = tokio::task::spawn_blocking(move || {
        let db = Connection::open_with_flags(&*private.file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        draw(&db, &private.symbols)
    });
    drawn.await.expect("drawing doesn't panic").unwrap_or_else(broken)
}

trait Page {
    fn into_response_page(self) -> Response;
}

impl Page for Html {
    fn into_response_page(self) -> Response {
        let only_ours = "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'";
        ([(header::CONTENT_SECURITY_POLICY, only_ours)], axum::response::Html(self.into_string())).into_response()
    }
}

fn broken(error: rusqlite::Error) -> Response {
    eprintln!("dashboard: {error}");
    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
}

/// The page around everything
fn sheet(title: &str, content: Html) -> Html {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                meta name="color-scheme" content="light dark";
                title { (title) " · Say So" }
                style { (Html::from_already_escaped_const(include_str!("dashboard.css"))) }
            }
            body { (content) }
        }
    }
}

fn draw(
    db: &Connection,
    symbols: &Symbols,
    troubles: &BTreeMap<&str, String>,
    choice: Choice,
    today: Date,
) -> rusqlite::Result<Html> {
    let apps = all_apps(db)?;
    let app = choice.app.filter(|app| apps.contains(app));
    let period = choice.days.filter(|days| PERIODS.iter().any(|(known, _)| known == days)).unwrap_or(30);
    let from = text(today - Duration::days(period - 1));
    let asked = Asked { db, app: app.as_deref(), from: &from };

    // Weeks and months say nothing over 30 days, so these always show a year
    let long = text(today - Duration::days(period.max(365)));
    let longer = Asked { from: &long, ..asked };
    let (weeks, months) = (longer.weeks()?, longer.months()?);
    let days = filled(longer.days()?, today, period);
    let monday = text(today - Duration::days(today.weekday().number_days_from_monday().into()));
    let month = text(today)[..7].to_owned();
    let find = |list: &[Used], label: &str| list.iter().find(|used| used.label == label).cloned().unwrap_or_default();
    let yesterday = find(&days, &text(today - Duration::days(1)));

    let newer = choice.notes.unwrap_or(0);
    let doubtful = asked.doubtful_days()?;
    let doubts = asked.doubts()?;
    let reports = asked.reports()?;
    let (problems, notes, nameless) = (asked.problems()?, asked.notes(newer)?, asked.without_names()?);
    let repositories = repositories(db, app.as_deref())?;
    let link = |app: Option<&str>, days: i64| match app {
        Some(app) => format!("?app={app}&days={days}"),
        None => format!("?days={days}"),
    };

    Ok(sheet(
        app.as_deref().unwrap_or("All apps"),
        html! {
                    header {
                        h1 { (app.as_deref().unwrap_or("All apps")) }
                        nav aria-label="App" {
                            a href=(link(None, period)) aria-current=[app.is_none().then_some("page")] { "All" }
                            @for each in &apps {
                                a href=(link(Some(each), period)) aria-current=[(app.as_ref() == Some(each)).then_some("page")] { (each) }
                            }
                        }
                        nav aria-label="Period" {
                            @for (days, name) in PERIODS {
                                a href=(link(app.as_deref(), days)) aria-current=[(days == period).then_some("page")] { (name) }
                            }
                        }
                    }
                    main {
                        @for (what, why) in troubles { p.trouble.wide { b { (what) } " " (why) } }
                        @if apps.is_empty() {
                            p.wide { "No app is known yet. Announce a release first: deploy/README.md says how." }
                        }
                        section.figures.wide {
                            (figure("Yesterday", yesterday.all, "used it"))
                            (figure("This week", find(&weeks, &monday).all, "since Monday"))
                            (figure("This month", find(&months, &month).all, "since the 1st"))
                            (figure("New this month", find(&months, &month).new, "first time ever"))
                        }
                        section.wide {
                            h2 { "Each day" }
                            (chart(&days, &doubtful))
                            p.legend { span.new {} "New" span.back {} "Returning"
                                @if !doubtful.is_empty() { span.odd {} "Over a fifth is doubtful, see below" } }
                        }
                        section { h2 { "Each week" } (chart(&weeks, &BTreeMap::new())) p.note { "By the Monday it begins with" } }
                        section { h2 { "Each month" } (chart(&months, &BTreeMap::new())) }
                        @if app.is_none() { section { h2 { "Apps" } (table("App", &asked.apps()?)) } }
                        section { h2 { "Versions" } (table("Version", &asked.versions()?)) }
                        section { h2 { "Systems" } (table("System", &asked.systems()?)) }
                        @if app.is_some() { section.wide { h2 { "Features" } (features(&asked.features()?)) } }
                        section.wide {
                            h2 { "Problems" }
                            @if reports.is_empty() { p.note { "No reports in this period." } } @else {
                                p.kinds { @for kind in &reports { span { b { (number(kind.all.most)) } " " (kind.label) } } }
                            }
                            @for problem in &problems {
                                details {
                                    summary { span { (number(problem.n)) } " " (problem.title) time { (problem.last) } }
                                    p.note {
                                        (problem.app) " " (problem.versions.replace(',', ", ")) " · "
                                        a href=(format!("/problems/{}", problem.id)) { "Newest report" }
                                        (issue(problem.issue.as_deref()))
                                    " · as in " (problem.stack_version) ":"
                                    }
                                    pre { (problem.stack) }
                                }
                            }
                        }
                        @if !nameless.is_empty() {
                            section.wide {
                                h2 { "Waiting for symbols" }
                                p.note { "Nothing in these is known as our own code. Upload what their build kept, or they go on without names after a week." }
                                @for report in &nameless { (listed(report, html! { (missing(symbols, &report.body)) })) }
                            }
                        }
                        @if !notes.is_empty() || !repositories.is_empty() {
                            section.wide id="written" {
                                h2 { "What people wrote" }
                                @if !repositories.is_empty() {
                                    form.note action="/issues" {
                                        label { "Issue " input name="number" type="number" min="1" required; }
                                        label { " in " select name="repository" { @for name in &repositories { option { (name) } } } } " "
                                        button { "Show its report" }
                                    }
                                }
                                @for report in notes.iter().take(NOTES_A_PAGE) { (listed(report, html! { (note(&report.body)) })) }
                                @if notes.len() > NOTES_A_PAGE {
                                    p { a href=(format!("{}&notes={}#written", link(app.as_deref(), period), newer + NOTES_A_PAGE)) { "Older ones" } }
                                }
                            }
                        }
                        section.wide {
                            h2 { "What to doubt" }
                            p.note {
                                "Anyone can send a message that looks like an app's, so take these numbers as good estimates. They count installations, not
                                people. A range means that some messages may have been counted twice."
                            }
                            @if !doubtful.is_empty() {
                                table {
                                    thead { tr { th { "Day" } th { "Over a fifth of it" } } }
                                    tbody { @for (day, why) in &doubtful { tr { td { (day) } td { (why) } } } }
                                }
                            }
                            @if !doubts.is_empty() {
                                table {
                                    thead { tr { th { "Noticed" } th { "App" } th.n { "Messages" } } }
                                    tbody { @for doubt in &doubts {
                                        tr { td { (doubt.what) } td { @if doubt.app.is_empty() { "not known" } @else { (doubt.app) } } td.n { (number(doubt.n)) } }
                                    } }
                                }
                            }
                        }
                    }
        },
    ))
}

fn listed(report: &Kept, what: Html) -> Html {
    html! {
        p.listed {
            a href=(format!("/reports/{}", report.id)) { (heading(report)) }
            (issue(report.issue.as_deref()))
            time { (report.day) }
        }
        p.written { (what) }
    }
}

fn heading(report: &Kept) -> String {
    format!("{} in {} {}", report.kind, report.app, report.version)
}

/// `address` is owner/name/issues/12
fn issue(address: Option<&str>) -> Html {
    html! {
        @if let Some((_, number)) = address.and_then(|address| address.rsplit_once('/')) {
            " · " a href=(format!("https://github.com/{}", address.unwrap_or_default())) { "Issue " (number) }
        }
    }
}

/// For an issue that is still there
fn draw_gone(repository: &str, number: i64) -> Html {
    sheet(
        "Deleted",
        html! {
            header { h1 { "The report behind issue " (number) " isn't here any more" } nav { a href="/" { "All" } } }
            main {
                section.wide {
                    p {
                        "Reports are deleted when someone asks for it, and after 90 days. Backups made before still have them. After
                        a restored backup, those that came later than the backup are missing too."
                    }
                    p {
                        "What a person wrote was never in the issue, so it can stay or be closed."
                        (issue(Some(&format!("{repository}/issues/{number}"))))
                    }
                }
            }
        },
    )
}

fn note(body: &str) -> String {
    serde_json::from_str::<Report>(body).ok().and_then(|report| report.note).unwrap_or_default()
}

/// The files that a report names and that have no symbols here. Those of the system never will.
fn missing(symbols: &Symbols, body: &str) -> String {
    let Ok(report) = serde_json::from_str::<Report>(body) else { return String::new() };
    if report.system == "android" && report.modules.is_empty() {
        return format!("the mapping file of build {}", report.build);
    }
    let unknown = report.modules.iter().filter_map(|module| match &module.id {
        Some(id) => (!symbols.has(&report.app, id)).then(|| format!("{} {id}", module.name)),
        None => Some(module.name.clone()),
    });
    unknown.collect::<Vec<_>>().join(", ")
}

fn draw_report(symbols: &Symbols, Shown { report, named, same }: &Shown) -> Html {
    let errors: Vec<Named> = named.as_ref().and_then(|named| serde_json::from_str(named).ok()).unwrap_or_default();
    let note = note(&report.body);
    sheet(
        &report.id,
        html! {
            header { h1 { (heading(report)) } nav { a href="/" { "All" } } }
            main {
                @if report.issue.is_some() { p.wide { "Told of on GitHub, without what the person wrote" (issue(report.issue.as_deref())) } }
                @if !note.is_empty() { section.wide { h2 { "What the person wrote" } p.written { (note) } } }
                @if named.is_none() && report.kind != "problem" {
                    section.wide { h2 { "Waiting for symbols" } p.written { (missing(symbols, &report.body)) } }
                }
                @for (i, error) in errors.iter().enumerate() {
                    section.wide {
                        h2 { @if i > 0 { "Caused by " } (error.kind) }
                        pre { @for spot in &error.stack {
                            span class=(if spot.origin == Origin::Ours { "ours" } else { "theirs" }) { (line(spot)) } "\n"
                        } }
                    }
                }
                section.wide { h2 { "As it came in on " (report.day) } pre { (pretty(&report.body)) } }
                @if !same.is_empty() {
                    section.wide { h2 { "The same problem" } @for id in same { p { a href=(format!("/reports/{id}")) { (id) } } } }
                }
            }
        },
    )
}

fn figure(name: &str, sum: Sum, what: &str) -> Html {
    html! { div { h2 { (name) } p { (range(sum)) } small { (what) } } }
}

fn chart(all: &[Used], odd: &BTreeMap<String, String>) -> Html {
    let top = scale(all.iter().map(|used| used.all.most).max().unwrap_or(0));
    let percent = |n: i64| format!("height:{:.2}%", n as f64 * 100.0 / top as f64);
    let named = all.len().div_ceil(6).max(1);
    html! {
        div.chart role="img" aria-label=(all.iter().map(|used| format!("{}: {}", used.label, range(used.all))).collect::<Vec<_>>().join(", ")) {
            div.scale { span { (number(top)) } span { (number(top / 2)) } span { "0" } }
            div.bars { @for (i, used) in all.iter().enumerate() {
                div.bar title={ (used.label) ": " (range(used.all)) ", " (range(used.new)) " new" } {
                    div.new style=(percent(used.new.most)) {}
                    div.back style=(percent(used.all.most - used.new.most)) {}
                    @if odd.contains_key(&used.label) { div.odd {} }
                    // Counted from the newest, whose name matters most
                    @if (all.len() - 1 - i).is_multiple_of(named) { span { (short(&used.label)) } }
                }
            } }
        }
    }
}

fn table(name: &str, all: &[Used]) -> Html {
    let sum: i64 = all.iter().map(|used| used.all.most).sum();
    html! {
        table {
            thead { tr { th { (name) } th {} th.n { "Share of use" } } }
            tbody { @for used in all.iter().take(12) {
                @let share = used.all.most as f64 * 100.0 / sum.max(1) as f64;
                tr title={ (range(used.all)) " days of use" } {
                    td { (used.label) } td.line { div style=(format!("width:{share:.1}%")) {} } td.n { (percent(share)) }
                }
            } }
        }
        @if all.len() > 12 { p.note { "and " (all.len() - 12) " more" } }
    }
}

fn features(all: &[Feature]) -> Html {
    html! {
        table.features {
            thead { tr { th { "Feature" } th { "How often on a day" } th.n { "Days of use with it" } } }
            tbody { @for feature in all {
                tr {
                    td { (feature.name) }
                    td.line { div.steps style=(format!("width:{:.1}%", feature.share * 100.0)) {
                        @for (i, (step, n)) in Step::ALL.iter().zip(feature.steps).enumerate() {
                            @if n > 0 { div class=(format!("step{i}")) style=(format!("flex-grow:{n}")) title={ (step.text()) " times: " (number(n)) } {} }
                        }
                    } }
                    td.n { (percent(feature.share * 100.0)) }
                }
            } }
        }
        p.legend { @for (i, step) in Step::ALL.iter().enumerate() { span class=(format!("step{i}")) {} (step.text()) } " times on a day" }
    }
}

/// Every day of the period, also those without anybody.
fn filled(known: Vec<Used>, today: Date, period: i64) -> Vec<Used> {
    let mut known: HashMap<String, Used> = known.into_iter().map(|used| (used.label.clone(), used)).collect();
    let days = (0..period).rev().map(|ago| text(today - Duration::days(ago)));
    days.map(|day| known.remove(&day).unwrap_or(Used { label: day, ..Used::default() })).collect()
}

/// The next number like 10, 20 or 50, which an axis can end on.
fn scale(most: i64) -> i64 {
    let steps = (0..18).flat_map(|zeros| [1, 2, 5].map(|n| n * 10_i64.pow(zeros)));
    steps.into_iter().find(|&n| n >= most.max(10)).unwrap_or(most)
}

fn text(day: Date) -> String {
    day.format(DAY).expect("every day has a year, month and day")
}

/// Without the year, which only the newest and oldest of a chart could tell apart
fn short(label: &str) -> &str {
    if label.len() == 10 { &label[5..] } else { label }
}

fn number(n: i64) -> String {
    let digits = n.to_string();
    let groups: Vec<&str> = digits.as_bytes().rchunks(3).rev().map(|group| str::from_utf8(group).expect("digits")).collect();
    groups.join("\u{202f}") // A narrow space, which no country reads as a decimal sign
}

fn range(sum: Sum) -> String {
    if sum.least == sum.most { number(sum.most) } else { format!("{}–{}", number(sum.least), number(sum.most)) }
}

fn percent(share: f64) -> String {
    if share > 0.0 && share < 1.0 { "< 1 %".into() } else { format!("{share:.0} %") }
}

fn pretty(json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(json).and_then(|value| serde_json::to_string_pretty(&value)).unwrap_or(json.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::Count;
    use crate::store::{Oddity, Store};
    use time::macros::date;

    /// The first message of an installation, on a day
    fn add(store: &mut Store, day: &str, first: &str, again: &str) {
        let body = format!(
            r#"{{"v":1,"app":"example","version":"1.4.0","system":"ios","day":"{day}","first":[{first}],"used":{{"scan":"2-5"}}{again}}}"#
        );
        store.count(&Count::read(body.as_bytes()).ok().unwrap().message, false).unwrap();
    }

    #[test]
    fn weeks_begin_on_monday_and_cross_the_year() {
        let mut store = Store::in_memory();
        store.announce("example", "1.4.0", &["scan".into(), "never".into()], 0).unwrap();
        add(&mut store, "2026-12-27", r#""week","month","ever""#, ""); // Sunday
        add(&mut store, "2026-12-28", r#""week""#, "");
        add(&mut store, "2027-01-01", r#""month""#, r#","again":true"#);
        add(&mut store, "2027-01-03", "", "");
        let asked = Asked { db: &store.db, app: Some("example"), from: "2026-12-01" };
        let of = |list: Vec<Used>| list.into_iter().map(|used| (used.label, used.all.least, used.all.most)).collect::<Vec<_>>();
        assert_eq!(of(asked.weeks().unwrap()), [("2026-12-21".into(), 1, 1), ("2026-12-28".into(), 1, 1)]);
        assert_eq!(of(asked.months().unwrap()), [("2026-12".into(), 1, 1), ("2027-01".into(), 0, 1)]);
        assert_eq!(asked.days().unwrap()[0].new, Sum { least: 1, most: 1 });
        let features = asked.features().unwrap();
        assert_eq!((features[0].steps, features[0].share), ([0, 4, 0, 0], 1.0));
        assert_eq!((features[1].name.as_str(), features[1].share), ("never", 0.0));
        let folder = tempfile::tempdir().unwrap();
        let symbols = Symbols::open(folder.path().into()).unwrap();
        let choice = Choice { app: None, days: None, notes: None };
        let page = draw(&store.db, &symbols, &BTreeMap::new(), choice, date!(2027 - 01 - 04)).unwrap().into_string();
        assert!(page.contains("0–1"), "a month whose only message may be a double is a range");
    }

    #[test]
    fn all_that_people_wrote_can_be_reached() {
        let store = Store::in_memory();
        for i in 0..45 {
            let body = serde_json::json!({ "note": format!("note {i}.") }).to_string();
            let sql =
                "insert into reports(id, day, app, version, kind, body) values(?, '2026-12-28', 'example', '1', 'problem', ?)";
            store.db.execute(sql, [&i.to_string(), &body]).unwrap();
        }
        let folder = tempfile::tempdir().unwrap();
        let symbols = Symbols::open(folder.path().into()).unwrap();
        let mut seen = 0;
        for (newer, has_more) in [(0, true), (20, true), (40, false)] {
            let choice = Choice { app: None, days: None, notes: Some(newer) };
            let page = draw(&store.db, &symbols, &BTreeMap::new(), choice, date!(2026 - 12 - 28)).unwrap().into_string();
            seen += page.matches("/reports/").count();
            assert_eq!(page.contains(&format!("?days=30&amp;notes={}#written", newer + 20)), has_more);
        }
        assert_eq!(seen, 45);
    }

    #[test]
    fn an_issue_leads_to_its_report_or_says_that_it_is_gone() {
        let mut store = Store::in_memory();
        store.announce("example", "1.4.0", &[], 0).unwrap();
        let sql = "insert into reports(id, day, app, version, kind, body, mark) values('a', '2026-10-01', 'example', '1', 'problem', '{}', 'm')";
        store.db.execute(sql, []).unwrap();
        store.repository_is(1, "me/example").unwrap();
        store.issue_opened(1, 40, "example", "written m", "", "2026-10-02", 0).unwrap();
        assert!(matches!(told(&store.db, "me/example", 40).unwrap(), Told::Here(id) if id == "a"));
        assert!(matches!(told(&store.db, "me/example", 41).unwrap(), Told::Unknown));
        assert!(matches!(told(&store.db, "me/other", 40).unwrap(), Told::Unknown));
        assert!(store.forget("a", "2026-12-28").unwrap());
        assert!(matches!(told(&store.db, "me/example", 40).unwrap(), Told::Gone));
        assert!(draw_gone("me/example", 40).into_string().contains("github.com/me/example/issues/40"));

        // The way there is on the page even if nobody wrote anything lately
        let folder = tempfile::tempdir().unwrap();
        let symbols = Symbols::open(folder.path().into()).unwrap();
        let choice = Choice { app: None, days: None, notes: None };
        let page = draw(&store.db, &symbols, &BTreeMap::new(), choice, date!(2026 - 12 - 28)).unwrap().into_string();
        assert!(page.contains(r#"action="/issues""#));
    }

    #[test]
    fn a_feature_that_fell_out_of_use_stays_in_the_list() {
        let mut store = Store::in_memory();
        store.announce("example", "1.4.0", &["scan".into(), "other".into()], 0).unwrap();
        add(&mut store, "2026-12-01", "", "");
        let asked = Asked { db: &store.db, app: Some("example"), from: "2026-12-28" };
        assert_eq!(asked.features().unwrap().iter().map(|feature| feature.share).collect::<Vec<_>>(), [0.0, 0.0]);
    }

    #[test]
    fn doubtful_days_are_marked() {
        let mut store = Store::in_memory();
        store.announce("example", "1.4.0", &["scan".into()], 0).unwrap();
        for i in 0..100 {
            add(&mut store, "2026-12-26", "", if i < 30 { r#","again":true"# } else { "" });
            add(&mut store, "2026-12-27", "", "");
        }
        // 600 of 1,300, with a restart between
        store.networks("2026-12-26", "example", 600, 600).unwrap();
        store.networks("2026-12-26", "example", 1, 700).unwrap();
        store.networks("2026-12-27", "example", 10, 100).unwrap();
        let doubtful = |store: &Store, app| Asked { db: &store.db, app, from: "2026-12-01" }.doubtful_days().unwrap();
        let days = doubtful(&store, Some("example"));
        assert_eq!(days.keys().collect::<Vec<_>>(), ["2026-12-26"]);
        assert_eq!(days["2026-12-26"], "came from one network, may be counted twice");

        let odd =
            r#"{"v":1,"app":"example","version":"9","system":"ios","day":"2026-12-27","first":[],"used":{"x":"1","y":"1"}}"#;
        let odd = Count::read(odd.as_bytes()).ok().unwrap().message;
        (0..25).for_each(|_| assert!(store.count(&odd, true).unwrap()));
        assert_eq!(doubtful(&store, Some("example")).get("2026-12-27"), None, "a fifth, but not over it");
        store.count(&odd, true).unwrap();
        assert_eq!(doubtful(&store, Some("example"))["2026-12-27"], "named something unknown");

        (0..200).for_each(|_| store.odd("2026-12-26", "", "report", Oddity::Refused).unwrap());
        assert!(!doubtful(&store, None)["2026-12-26"].contains("refused"), "reports say nothing about counts");
        (0..200).for_each(|_| store.odd("2026-12-26", "", "count", Oddity::Refused).unwrap());
        assert!(doubtful(&store, None)["2026-12-26"].contains("was refused"));
        assert!(!doubtful(&store, Some("example"))["2026-12-26"].contains("refused"));
    }

    #[test]
    fn an_axis_ends_on_a_round_number() {
        assert_eq!([0, 10, 11, 21, 1234, 5001].map(scale), [10, 10, 20, 50, 2000, 10_000]);
        assert_eq!(number(1234567), "1\u{202f}234\u{202f}567");
    }
}
