//! Counts use and takes in crash reports from native apps, without tracking anyone. docs/design.md says how and why.
mod dashboard;
mod messages;
mod networks;
mod numbers;
mod receive;
mod store;

use receive::Receiver;
use std::{env, error::Error, net::SocketAddr, path::PathBuf, time::Duration};
use store::Store;
use time::OffsetDateTime;
use tokio::{net::TcpListener, signal::unix};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let folder = PathBuf::from(env::var_os("SAY_SO_DATA").unwrap_or("data".into()));
    std::fs::create_dir_all(&folder)?;
    let file = folder.join("say-so.db");
    let receiver = Receiver::new(Store::open(&file)?, || OffsetDateTime::now_utc().date());

    // Two ports, so that a firewall or a container can keep the private one off the internet
    let public = TcpListener::bind(env::var("SAY_SO_PUBLIC").unwrap_or("127.0.0.1:8080".into())).await?;
    let private = TcpListener::bind(env::var("SAY_SO_PRIVATE").unwrap_or("127.0.0.1:8081".into())).await?;
    println!("for apps: {}, for you: {}", public.local_addr()?, private.local_addr()?);

    let tidying = receiver.clone();
    tokio::spawn(async move {
        let mut minute = tokio::time::interval(Duration::from_secs(60));
        loop {
            minute.tick().await;
            if let Err(error) = tidying.tidy() {
                eprintln!("tidying: {error}");
            }
        }
    });
    let mut end = unix::signal(unix::SignalKind::terminate())?;
    let stopped = receiver.clone();
    let for_apps = receiver.router().into_make_service_with_connect_info::<SocketAddr>();
    tokio::select! {
        ended = axum::serve(public, for_apps).into_future() => ended?,
        ended = axum::serve(private, dashboard::router(receiver, file)).into_future() => ended?,
        _ = end.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    stopped.tidy()?;
    Ok(())
}
