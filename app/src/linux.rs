//! What a Linux desktop has for the crate: its name and an HTTP client.
use crate::{Device, Platform, Posted, SystemCrash};
use std::time::Duration;
use std::{fs, io, sync::Arc};
use ureq::tls::{RootCerts, TlsConfig};
use ureq::{Agent, Error, Timeout};

pub struct Linux(Agent);

impl Linux {
    pub fn new() -> Linux {
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .build();
        let config = Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(Duration::from_secs(30)))
            .user_agent("say-so")
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .build();
        Linux(config.into())
    }
}

impl Default for Linux {
    fn default() -> Linux {
        Linux::new()
    }
}

impl Platform for Linux {
    fn device(&self) -> Device {
        // The first is the system's own, seen from inside a Flatpak
        let release =
            ["/run/host/os-release", "/etc/os-release"].iter().find_map(|file| fs::read_to_string(file).ok()).unwrap_or_default();
        let value = |name: &str| {
            release
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
                .unwrap_or_default()
                .trim_matches('"')
                .to_owned()
        };
        Device {
            system: "linux".into(),
            version: format!("{} {}", value("ID"), value("VERSION_ID")).trim().into(),
            main_version: None, // There are too many systems, each with too few people
            model: None,
            notes_native_crashes: false,
        }
    }

    fn post(&self, url: String, body: Vec<u8>) -> Posted {
        match self.0.post(url).content_type("application/json").send(body) {
            Ok(mut answer) => Posted::Answered {
                status: answer.status().as_u16(),
                body: answer.body_mut().with_config().limit(1024).read_to_vec().unwrap_or_default(),
            },
            Err(Error::HostNotFound | Error::ConnectionFailed | Error::Tls(_) | Error::Rustls(_)) => Posted::NotSent,
            Err(Error::Timeout(Timeout::Resolve | Timeout::Connect)) => Posted::NotSent,
            Err(Error::Io(error)) if is_before_sending(&error) => Posted::NotSent,
            Err(_) => Posted::NoAnswer,
        }
    }

    fn crashes(&self, _: i64) -> Vec<SystemCrash> {
        vec![]
    }
}

fn is_before_sending(error: &io::Error) -> bool {
    use io::ErrorKind::{ConnectionRefused, HostUnreachable, NetworkUnreachable};
    let tls = error.get_ref().and_then(|error| error.downcast_ref::<rustls::Error>());
    // The login page of a public network has another certificate, or none
    matches!(error.kind(), ConnectionRefused | HostUnreachable | NetworkUnreachable)
        || matches!(tls, Some(rustls::Error::InvalidCertificate(_) | rustls::Error::InvalidMessage(_)))
}
