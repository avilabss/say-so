//! The two addresses that apps send to. The only part that the internet reaches.
use crate::messages::{Count, DAY, Read, Refused, Report};
use crate::networks::{Networks, Shares};
use crate::store::{Kept, Oddity, Store};
use axum::extract::{ConnectInfo, DefaultBodyLimit, State};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, body::Bytes, http::HeaderMap, http::StatusCode, routing::post};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use time::{Date, OffsetDateTime};

pub struct Receiver {
    store: Mutex<Store>,
    networks: Networks,
    /// By day and app
    shares: Mutex<HashMap<(String, String), Shares>>,
    today: fn() -> Date,
    /// What doesn't work now, by whom it is about. For the dashboard, as nobody reads a log
    troubles: Mutex<BTreeMap<&'static str, String>>,
    /// Held while a report is on its way to GlitchTip or gets an issue, so that nobody deletes it here just before it arrives there
    delivery: Mutex<()>,
}

impl Receiver {
    pub fn new(store: Store, today: fn() -> Date) -> Arc<Receiver> {
        Arc::new(Receiver {
            store: Mutex::new(store),
            networks: Networks::new(),
            shares: Default::default(),
            today,
            troubles: Default::default(),
            delivery: Default::default(),
        })
    }

    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/count", post(count).layer(DefaultBodyLimit::max(4 << 10)))
            .route("/report", post(report).layer(DefaultBodyLimit::max(64 << 10)))
            .with_state(self.clone())
    }

    /// `at` is when it was announced first, if that isn't now.
    pub fn announce(&self, app: &str, version: &str, features: &[String], at: Option<OffsetDateTime>) -> rusqlite::Result<()> {
        self.store().announce(app, version, features, at.unwrap_or_else(OffsetDateTime::now_utc).unix_timestamp())
    }

    pub fn delivery(&self) -> MutexGuard<'_, ()> {
        self.delivery.lock().unwrap_or_else(PoisonError::into_inner) // It protects nothing that could be half done
    }

    /// Waits while something is on its way, mostly for one request, which is given up after half a minute.
    pub fn forget(&self, id: &str) -> rusqlite::Result<bool> {
        let _alone = self.delivery();
        self.store().forget(id, &self.today())
    }

    /// Locked until what this returns is dropped. In the head of a `for`, or before an argument that needs it too, that is too late
    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap()
    }

    /// How the last try went. A trouble is logged once, not each time.
    pub fn went(&self, what: &'static str, how: Result<(), String>) {
        let mut troubles = self.troubles.lock().unwrap();
        match how {
            Ok(()) => drop(troubles.remove(what)),
            Err(why) => {
                if troubles.get(what) != Some(&why) {
                    eprintln!("{what}: {why}");
                }
                troubles.insert(what, why);
            }
        }
    }

    pub fn troubles(&self) -> BTreeMap<&'static str, String> {
        self.troubles.lock().unwrap().clone()
    }

    /// Due every minute: the busiest networks go into the store, quiet ones and old reports go.
    pub fn tidy(&self) -> rusqlite::Result<()> {
        let today = self.today();
        self.networks.tidy();
        let mut shares = self.shares.lock().unwrap();
        let mut store = self.store.lock().unwrap();
        for ((day, app), shares) in shares.iter_mut() {
            store.networks(day, app, shares.largest, shares.more)?;
            shares.more = 0;
        }
        shares.retain(|(day, _), _| *day == today);
        store.forget_old_reports(&today)?;
        Ok(())
    }

    fn today(&self) -> String {
        (self.today)().format(DAY).expect("every day has a year, month and day")
    }

    fn odd(&self, app: &str, message: &str, what: Oddity) -> Result<(), Failed> {
        Ok(self.store.lock().unwrap().odd(&self.today(), app, message, what)?)
    }
}

/// The disk is full or broken. The app keeps its message and comes again.
struct Failed(rusqlite::Error);

impl From<rusqlite::Error> for Failed {
    fn from(error: rusqlite::Error) -> Failed {
        Failed(error)
    }
}

impl IntoResponse for Failed {
    fn into_response(self) -> Response {
        eprintln!("store: {}", self.0);
        StatusCode::SERVICE_UNAVAILABLE.into_response()
    }
}

type Answer = Result<Response, Failed>;

async fn count(
    State(receiver): State<Arc<Receiver>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let network = receiver.networks.of(sender(&headers, peer));
    if !receiver.networks.may_count(network) {
        receiver.odd("", "count", Oddity::Limited)?;
        return Ok(StatusCode::TOO_MANY_REQUESTS.into_response());
    }
    let Read { message: count, unknown_fields } = match Count::read(&body) {
        Ok(read) => read,
        Err(Refused::Wrong(why)) => {
            receiver.odd("", "count", Oddity::Refused)?;
            return Ok((StatusCode::BAD_REQUEST, why).into_response());
        }
        Err(Refused::TooNew) => {
            receiver.odd("", "count", Oddity::TooNew)?;
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
    };
    let today = receiver.today();
    if count.day != today {
        return Ok((StatusCode::CONFLICT, Json(serde_json::json!({ "day": today }))).into_response());
    }
    if receiver.store.lock().unwrap().count(&count, unknown_fields)? {
        receiver.shares.lock().unwrap().entry((today, count.app)).or_default().add(network);
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn report(
    State(receiver): State<Arc<Receiver>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    if !receiver.networks.may_report(receiver.networks.of(sender(&headers, peer))) {
        receiver.odd("", "report", Oddity::Limited)?;
        return Ok(StatusCode::TOO_MANY_REQUESTS.into_response());
    }
    let Read { message: report, unknown_fields } = match Report::read(&body) {
        Ok(read) => read,
        Err(Refused::Wrong(why)) => {
            receiver.odd("", "report", Oddity::Refused)?;
            return Ok((StatusCode::BAD_REQUEST, why).into_response());
        }
        Err(Refused::TooNew) => {
            receiver.odd("", "report", Oddity::TooNew)?;
            return Ok(StatusCode::SERVICE_UNAVAILABLE.into_response());
        }
    };
    if unknown_fields {
        receiver.odd(&report.app, "report", Oddity::UnknownField)?;
    }
    let kept = receiver.store.lock().unwrap().report(&report, &receiver.today())?;
    Ok(match kept {
        Kept::Yes => StatusCode::NO_CONTENT,
        Kept::Unknown | Kept::Full => StatusCode::SERVICE_UNAVAILABLE,
    }
    .into_response())
}

/// The proxy in front adds the address it was called from as the last one. Without a proxy it is the caller's own.
fn sender(headers: &HeaderMap, peer: SocketAddr) -> IpAddr {
    let last = headers
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .and_then(|value| value.to_str().ok()?.rsplit(',').next()?.trim().parse().ok());
    last.unwrap_or(peer.ip())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use std::{fs, path::Path};
    use time::macros::date;
    use tower::ServiceExt;

    /// The day in all samples
    fn receiver() -> Arc<Receiver> {
        let receiver = Receiver::new(Store::in_memory(), || date!(2026 - 12 - 28));
        receiver.announce("example", "1.4.0", &["scan".into(), "export".into()], None).unwrap();
        receiver
    }

    async fn send(receiver: &Arc<Receiver>, path: &str, body: impl Into<Body>) -> (StatusCode, String) {
        let mut request = Request::post(path).body(body.into()).unwrap();
        request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 9))));
        let answer = receiver.router().oneshot(request).await.unwrap();
        let status = answer.status();
        (status, String::from_utf8(axum::body::to_bytes(answer.into_body(), 1000).await.unwrap().to_vec()).unwrap())
    }

    fn samples(folder: &str) -> Vec<(String, Vec<u8>)> {
        let files = fs::read_dir(Path::new("../messages/v1").join(folder)).unwrap();
        let all: Vec<_> =
            files.map(|file| file.unwrap().path()).map(|path| (path.display().to_string(), fs::read(path).unwrap())).collect();
        assert!(!all.is_empty());
        all
    }

    fn sample(name: &str) -> String {
        fs::read_to_string(Path::new("../messages/v1").join(name)).unwrap()
    }

    fn number(receiver: &Receiver, sql: &str) -> i64 {
        receiver.store.lock().unwrap().db.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    #[tokio::test]
    async fn samples_get_the_answer_their_folder_says() {
        let receiver = receiver();
        for (path, folder, status) in [
            ("/count", "count/accepted", StatusCode::NO_CONTENT),
            ("/count", "count/refused", StatusCode::BAD_REQUEST),
            ("/report", "report/accepted", StatusCode::NO_CONTENT),
            ("/report", "report/refused", StatusCode::BAD_REQUEST),
        ] {
            for (name, body) in samples(folder) {
                assert_eq!(send(&receiver, path, body).await.0, status, "{name}");
            }
        }
    }

    #[tokio::test]
    async fn another_day_gets_ours_and_counts_nothing() {
        let receiver = receiver();
        let body = sample("count/accepted/usual.json").replace("2026-12-28", "2026-12-29");
        assert_eq!(send(&receiver, "/count", body).await, (StatusCode::CONFLICT, r#"{"day":"2026-12-28"}"#.into()));
        assert_eq!(number(&receiver, "select count(*) from users"), 0);
    }

    #[tokio::test]
    async fn a_count_only_raises_sums() {
        let receiver = receiver();
        for name in ["usual", "usual", "again", "first-ever", "nothing-new"] {
            send(&receiver, "/count", sample(&format!("count/accepted/{name}.json"))).await;
        }
        assert_eq!(number(&receiver, "select n * 100 + week * 10 + ever from users where again = 0"), 4 * 100 + 3 * 10 + 1);
        assert_eq!(number(&receiver, "select n from users where again = 1"), 1);
        assert_eq!(number(&receiver, "select sum(told) from users"), 4);
        assert_eq!(number(&receiver, "select n from uses where feature = 'scan' and step = '6-20'"), 3);
    }

    #[tokio::test]
    async fn what_the_server_does_not_know_is_noted_without_its_name() {
        let receiver = receiver();
        let usual = sample("count/accepted/usual.json");
        for body in [
            usual.replace("example", "someone-elses"),
            usual.replace("1.4.0", "9.9.9"),
            usual.replace("export", "invented"),
            usual.replace("android", "newos"),
            usual.replace("\"v\": 1", "\"v\": 2"),
            sample("count/accepted/unknown-field.json"),
        ] {
            assert_eq!(send(&receiver, "/count", body).await.0, StatusCode::NO_CONTENT);
        }
        assert_eq!(number(&receiver, "select sum(n) from users"), 3, "an unknown version still counts for the app");
        assert_eq!(number(&receiver, "select n from users where version = 'other'"), 1);
        assert_eq!(number(&receiver, "select sum(n) from oddities"), 6);
        assert_eq!(number(&receiver, "select count(*) from oddities where app not in ('', 'example')"), 0);
    }

    #[tokio::test]
    async fn a_report_waits_until_its_version_is_known_and_a_resend_is_one() {
        let receiver = receiver();
        let body = sample("report/accepted/with-note.json").replace("1.4.0", "1.5.0");
        assert_eq!(send(&receiver, "/report", body.clone()).await.0, StatusCode::SERVICE_UNAVAILABLE);
        receiver.announce("example", "1.5.0", &[], None).unwrap();
        for _ in 0..2 {
            assert_eq!(send(&receiver, "/report", body.clone()).await.0, StatusCode::NO_CONTENT);
        }
        assert_eq!(number(&receiver, "select count(*) from reports"), 1);
        assert_eq!(send(&receiver, "/report", body.replace("aarch64", "riscv64")).await.0, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn a_report_is_stored_as_it_was_sent() {
        let receiver = receiver();
        let read = |body: &[u8]| serde_json::from_slice::<serde_json::Value>(body).unwrap();
        for (name, body) in samples("report/accepted") {
            let id = read(&body)["id"].as_str().unwrap().to_owned();
            send(&receiver, "/report", body.clone()).await;
            let store = receiver.store.lock().unwrap();
            let kept: String = store.db.query_row("select body from reports where id = ?", [id], |row| row.get(0)).unwrap();
            assert!(read(kept.as_bytes()) == read(&body) || name.contains("unknown-field"), "{name}");
        }
    }

    #[tokio::test]
    async fn unknown_fields_are_not_stored() {
        let receiver = receiver();
        send(&receiver, "/report", sample("report/accepted/unknown-field.json")).await;
        assert_eq!(number(&receiver, "select count(*) from reports where body not like '%later%'"), 1);
    }

    #[tokio::test]
    async fn too_much_is_refused_for_good() {
        let receiver = receiver();
        assert_eq!(send(&receiver, "/count", vec![b' '; 5 << 10]).await.0, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(send(&receiver, "/report", vec![b' '; 65 << 10]).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn invented_system_versions_cannot_fill_the_disk() {
        let receiver = receiver();
        receiver
            .store
            .lock()
            .unwrap()
            .db
            .execute_batch(
                "with recursive i(n) as (select 1 union all select n + 1 from i where n < 50000)
             insert into users select '2026-12-28', 'example', 'v' || n, 'ios', '', 0, 1, 0, 0, 0, 0, 0 from i",
            )
            .unwrap();
        send(&receiver, "/count", sample("count/accepted/usual.json")).await;
        assert_eq!(number(&receiver, "select count(*) from users where system = 'android' and system_version = ''"), 1);
    }

    #[tokio::test]
    async fn the_busiest_network_is_noted_and_old_reports_go() {
        let receiver = receiver();
        for _ in 0..3 {
            send(&receiver, "/count", sample("count/accepted/usual.json")).await;
        }
        send(&receiver, "/report", sample("report/accepted/with-note.json")).await;
        receiver.store.lock().unwrap().db.execute("update reports set day = '2026-09-29'", []).unwrap(); // 90 days ago
        receiver.tidy().unwrap();
        assert_eq!(number(&receiver, "select largest * 10 + total from networks"), 33);
        send(&receiver, "/count", sample("count/accepted/usual.json")).await;
        receiver.tidy().unwrap();
        receiver.tidy().unwrap();
        assert_eq!(number(&receiver, "select largest * 10 + total from networks"), 44);
        assert_eq!(number(&receiver, "select count(*) from reports"), 0);
    }

    #[test]
    fn only_the_proxys_own_word_counts_for_the_sender() {
        let mut headers = HeaderMap::new();
        let peer = SocketAddr::from(([10, 0, 0, 2], 9));
        assert_eq!(sender(&headers, peer), peer.ip());
        headers.insert("x-forwarded-for", "1.1.1.1, 203.0.113.9".parse().unwrap());
        assert_eq!(sender(&headers, peer).to_string(), "203.0.113.9");
    }
}
