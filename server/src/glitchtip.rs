//! Hands finished reports to GlitchTip, which shows and searches them.
use crate::messages::Report;
use crate::names::{Named, Origin};
use serde_json::{Value, json};
use ureq::Agent;

pub struct GlitchTip {
    agent: Agent,
    address: String,
}

pub enum Trouble {
    /// It can't take anything now
    Down(String),
    /// It will never take this one
    Refused(String),
}

impl GlitchTip {
    /// `address` as GlitchTip shows it for a project: `http://key@host:8000/1`
    pub fn new(agent: Agent, address: &str) -> Result<GlitchTip, String> {
        let parts = || {
            let (scheme, rest) = address.split_once("://")?;
            let (key, rest) = rest.split_once('@')?;
            let (host, project) = rest.rsplit_once('/')?;
            let whole = !key.is_empty() && !host.is_empty() && project.parse::<u32>().is_ok();
            whole.then(|| format!("{scheme}://{host}/api/{project}/store/?sentry_key={key}"))
        };
        let address = parts().ok_or("SAY_SO_GLITCHTIP needs an address like http://key@host:8000/1")?;
        Ok(GlitchTip { agent, address })
    }

    pub fn send(&self, event: &Value) -> Result<(), Trouble> {
        let mut answer = self.agent.post(&self.address).send_json(event).map_err(|error| Trouble::Down(error.to_string()))?;
        let status = answer.status().as_u16();
        if status == 200 {
            return Ok(());
        }
        let why = format!("{status} {}", answer.body_mut().read_to_string().unwrap_or_default());
        Err(if matches!(status, 400 | 413 | 422) { Trouble::Refused(why) } else { Trouble::Down(why) })
    }
}

/// In Sentry's format, https://develop.sentry.dev/sdk/data-model/event-payloads/. It lists what is older first
pub fn event(report: &Report, errors: &[Named], problem: &str, title: &str) -> Value {
    let values = errors.iter().enumerate().rev().map(|(i, error)| {
        let frames = error.stack.iter().rev().map(|spot| {
            json!({
                "function": spot.name,
                "filename": spot.file,
                "lineno": spot.line,
                "package": spot.module,
                "in_app": spot.origin == Origin::Ours,
            })
        });
        json!({
            "type": error.kind,
            "value": if i == 0 { title } else { "" },
            "stacktrace": { "frames": frames.collect::<Vec<_>>() },
        })
    });
    json!({
        "event_id": report.id,
        // Only the day is known. Its beginning is never in the future
        "timestamp": format!("{}T00:00:00Z", report.day),
        "platform": match report.source.as_str() {
            "kotlin" => "java",
            "dotnet" => "csharp",
            _ => "native",
        },
        "level": "error",
        "fingerprint": [problem],
        "release": format!("{}@{}", report.app, report.version),
        "dist": report.build,
        // GlitchTip can show one of these at a time, and an app is what one wants to look at
        "environment": report.app,
        "exception": { "values": values.collect::<Vec<_>>() },
        "contexts": {
            "os": { "name": report.system, "version": report.system_version },
            "device": { "model": report.device, "arch": report.arch },
        },
        "tags": { "problem": problem, "kind": report.kind, "source": report.source, "note": report.note.as_ref().map(|_| "yes") },
        "extra": { "note": report.note, "times": report.times },
        "sdk": { "name": "say-so", "version": report.lib },
    })
}
