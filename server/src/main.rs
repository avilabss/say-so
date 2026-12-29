//! Counts use and takes in crash reports from native apps, without tracking anyone. docs/design.md says how and why.
mod dashboard;
mod github;
mod glitchtip;
mod messages;
mod names;
mod networks;
mod numbers;
mod problems;
mod receive;
mod settings;
mod store;
mod symbols;
mod work;

use github::Bridge;
use glitchtip::GlitchTip;
use receive::Receiver;
use settings::Settings;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, atomic::AtomicU64};
use std::{error::Error, net::SocketAddr, thread, time::Duration};
use store::Store;
use symbols::Symbols;
use time::OffsetDateTime;
use tokio::{net::TcpListener, signal::unix, time::interval};
use ureq::Agent;
use work::Work;

/// Someone who watches the dashboard while trying something shouldn't have to wait long. It costs one small query
const LOOK_FOR_REPORTS: Duration = Duration::from_secs(5);
/// Costs 48 of the 5,000 questions an hour that GitHub allows for each repository
const LOOK_AT_ISSUES: Duration = Duration::from_secs(5 * 60);

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let settings = Settings::read()?;
    std::fs::create_dir_all(&settings.data)?;
    let file = settings.data.join("say-so.db");
    let receiver = Receiver::new(Store::open(&file)?, || OffsetDateTime::now_utc().date());
    let symbols = Arc::new(Symbols::open(settings.data.join("symbols"))?);
    let uploads = Arc::new(AtomicU64::new(0));

    let agent = Agent::new_with_config(
        Agent::config_builder()
            // Both answer within a second. After this they are down, and someone who deletes a report may be waiting
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .max_redirects(0) // A repository or issue that moved is for whoever runs this to decide about
            .user_agent("say-so-server")
            .build(),
    );
    let glitchtip = settings.glitchtip.map(|address| GlitchTip::new(agent.clone(), &address)).transpose()?;
    let bridge = settings.github.map(|github| Bridge::new(agent, github)).transpose()?;

    // Two ports, so that a firewall or a container can keep the private one off the internet
    let public = TcpListener::bind(settings.public).await?;
    let private = TcpListener::bind(settings.private).await?;
    println!("for apps: {}, for you: {}", public.local_addr()?, private.local_addr()?);

    let tidying = receiver.clone();
    tokio::spawn(async move {
        let mut minute = interval(Duration::from_secs(60));
        loop {
            minute.tick().await;
            if let Err(error) = tidying.tidy() {
                eprintln!("tidying: {error}");
            }
        }
    });
    let mut work = Work::new(receiver.clone(), symbols.clone(), uploads.clone(), glitchtip);
    again_and_again("Reports", LOOK_FOR_REPORTS, receiver.clone(), move |_| {
        work.round(OffsetDateTime::now_utc().date()).map_err(|error| error.to_string())
    });
    if let Some(mut bridge) = bridge {
        again_and_again("GitHub", LOOK_AT_ISSUES, receiver.clone(), move |receiver| {
            bridge.round(receiver, OffsetDateTime::now_utc())
        });
    }
    let mut end = unix::signal(unix::SignalKind::terminate())?;
    let stopped = receiver.clone();
    let for_apps = receiver.router().into_make_service_with_connect_info::<SocketAddr>();
    tokio::select! {
        ended = axum::serve(public, for_apps).into_future() => ended?,
        ended = axum::serve(private, dashboard::router(receiver, file, symbols, uploads)).into_future() => ended?,
        _ = end.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    stopped.tidy()?;
    Ok(())
}

/// On a thread of its own, as this waits for the disk and for other servers.
fn again_and_again(
    what: &'static str,
    every: Duration,
    receiver: Arc<Receiver>,
    mut work: impl FnMut(&Receiver) -> Result<(), String> + Send + 'static,
) {
    thread::spawn(move || {
        loop {
            // A mistake in reading one odd file must not end this for good without a word
            let how = catch_unwind(AssertUnwindSafe(|| work(&receiver)));
            receiver.went(what, how.unwrap_or(Err("stopped by a mistake in the server, see its log".into())));
            thread::sleep(every);
        }
    });
}
