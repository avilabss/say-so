//! What apps send. docs/messages.md is the rule, the samples in messages/ are the test.
use serde::de::{DeserializeOwned, Error, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Formatter};
use time::{Date, format_description::BorrowedFormatItem, macros::format_description};

pub const DAY: &[BorrowedFormatItem<'_>] = format_description!("[year]-[month]-[day]");

const SYSTEMS: [&str; 6] = ["android", "ios", "ipados", "linux", "macos", "windows"];
const ARCHS: [&str; 4] = ["aarch64", "arm", "x86", "x86_64"];
const KINDS: [&str; 6] = ["abort", "exception", "fault", "hang", "panic", "problem"];
const SOURCES: [&str; 10] = [
    "android-exit-info",
    "dotnet",
    "gdscript",
    "kotlin",
    "metrickit",
    "panic-hook",
    "person",
    "signal",
    "windows-event-log",
    "windows-filter",
];

#[derive(Debug, PartialEq)]
pub enum Refused {
    /// Can never be accepted
    Wrong(String),
    /// May be right, but is newer than this server
    TooNew,
}

type Checked = Result<(), Refused>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum First {
    Week,
    Month,
    Ever,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub enum Step {
    #[serde(rename = "1")]
    Once,
    #[serde(rename = "2-5")]
    Few,
    #[serde(rename = "6-20")]
    Some,
    #[serde(rename = "21+")]
    Many,
}

impl Step {
    pub const ALL: [Step; 4] = [Step::Once, Step::Few, Step::Some, Step::Many];

    pub fn text(self) -> &'static str {
        match self {
            Step::Once => "1",
            Step::Few => "2-5",
            Step::Some => "6-20",
            Step::Many => "21+",
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct Count {
    pub app: String,
    pub version: String,
    pub system: String,
    #[serde(default, deserialize_with = "present")]
    pub system_version: Option<String>,
    pub day: String,
    pub first: Vec<First>,
    #[serde(default, deserialize_with = "features")]
    pub used: Option<BTreeMap<String, Step>>,
    #[serde(default, deserialize_with = "present")]
    pub again: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub v: u64,
    pub id: String,
    pub app: String,
    pub version: String,
    pub build: String,
    pub system: String,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub system_version: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub arch: String,
    pub lib: String,
    pub source: String,
    pub kind: String,
    pub day: String,
    pub times: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<Module>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<Mistake>>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Module {
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Mistake {
    #[serde(rename = "type")]
    pub kind: String,
    pub stack: Vec<Place>,
}

/// Either `module` and `at`, or `name` and perhaps `line`
#[derive(Debug, Serialize, Deserialize)]
pub struct Place {
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub module: Option<usize>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// A message, and whether it had fields that this server doesn't know.
pub struct Read<T> {
    pub message: T,
    pub unknown_fields: bool,
}

impl Count {
    pub fn read(body: &[u8]) -> Result<Read<Count>, Refused> {
        let read: Read<Count> = read(body)?;
        read.message.check()?;
        Ok(read)
    }

    fn check(&self) -> Checked {
        head(&self.app, &self.version)?;
        day(&self.day)?;
        let first = |flag| self.first.contains(&flag);
        rule(self.first.iter().enumerate().all(|(i, flag)| !self.first[..i].contains(flag)), "a flag twice in first")?;
        rule(!first(First::Ever) || first(First::Week) && first(First::Month), "ever without week and month")?;
        if let Some(version) = &self.system_version {
            rule(self.system != "linux", "system_version on linux")?;
            rule(
                matches!(version.as_bytes(), [b'1'..=b'9'] | [b'1'..=b'9', b'0'..=b'9']),
                "system_version is not a main version",
            )?;
        }
        rule(self.used.iter().flatten().all(|(feature, _)| is_name(feature)), "a feature's name")?;
        rule(self.again != Some(false), "again is only ever true")?;
        listed(&self.system, &SYSTEMS, "system")
    }
}

impl Report {
    pub fn read(body: &[u8]) -> Result<Read<Report>, Refused> {
        let read: Read<Report> = read(body)?;
        read.message.check()?;
        Ok(read)
    }

    fn check(&self) -> Checked {
        head(&self.app, &self.version)?;
        rule(self.id.len() == 32 && is_hex(&self.id), "id")?;
        rule(is_version(&self.build), "build")?;
        rule(is_version(&self.lib), "lib")?;
        rule(self.system_version.as_ref().is_none_or(|text| sized(text, 64)), "system_version")?;
        rule(self.device.as_ref().is_none_or(|text| sized(text, 64)), "device")?;
        rule(self.times > 0, "times")?;
        rule(self.note.as_ref().is_none_or(|text| sized(text, 4000)), "note")?;
        day(&self.day)?;

        rule(self.modules.len() <= 64, "too many modules")?;
        for module in &self.modules {
            rule(module.id.as_ref().is_none_or(|id| sized(id, 64) && is_hex(id)), "a module's id")?;
            rule(sized(&module.name, 128) && !module.name.contains(['/', '\\']), "a module's name")?;
        }
        rule((self.kind == "problem") == (self.source == "person"), "problem and person belong together")?;
        match &self.errors {
            None => rule(self.kind == "problem" && self.note.is_some(), "neither errors nor a person's problem")?,
            Some(errors) => {
                rule(self.kind != "problem", "a problem with errors")?;
                rule((1..=4).contains(&errors.len()), "number of errors")?;
                for error in errors {
                    rule(sized(&error.kind, 128) && !error.kind.contains([' ', '/', '\\']), "an error's type")?;
                    rule(error.stack.len() <= 128, "too many places")?;
                    rule(error.stack.iter().all(|place| place.is_right(self.modules.len())), "a place")?;
                    let named = error.stack.iter().all(|place| place.name.is_some());
                    rule(named || !matches!(self.source.as_str(), "kotlin" | "gdscript"), "a place by its address in a script")?;
                }
            }
        }
        listed(&self.system, &SYSTEMS, "system")?;
        listed(&self.arch, &ARCHS, "arch")?;
        listed(&self.source, &SOURCES, "source")?;
        listed(&self.kind, &KINDS, "kind")
    }
}

impl Place {
    fn is_right(&self, modules: usize) -> bool {
        match self {
            Place { module: Some(module), at: Some(at), name: None, line: None } => *module < modules && *at < 1 << 53,
            Place { module: None, at: None, name: Some(name), line } => sized(name, 256) && *line != Some(0),
            _ => false,
        }
    }
}

/// Serde takes `null` for a missing value. Here it is a mistake.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(from: D) -> Result<Option<T>, D::Error> {
    T::deserialize(from).map(Some)
}

/// Serde lets the last one win when a name appears twice.
fn features<'de, D: Deserializer<'de>>(from: D) -> Result<Option<BTreeMap<String, Step>>, D::Error> {
    struct Features;
    impl<'de> Visitor<'de> for Features {
        type Value = BTreeMap<String, Step>;

        fn expecting(&self, to: &mut Formatter) -> fmt::Result {
            to.write_str("features and how often they were used")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut from: A) -> Result<Self::Value, A::Error> {
            let mut all = BTreeMap::new();
            while let Some((feature, step)) = from.next_entry()? {
                if all.insert(feature, step).is_some() {
                    return Err(A::Error::custom("a feature twice"));
                }
            }
            Ok(all)
        }
    }
    from.deserialize_map(Features).map(Some)
}

/// `v` first: what follows can only be judged by the rules of that version.
fn read<T: DeserializeOwned>(body: &[u8]) -> Result<Read<T>, Refused> {
    #[derive(Deserialize)]
    struct Version {
        v: u64,
    }
    let wrong = |error: serde_json::Error| Refused::Wrong(error.to_string());
    match serde_json::from_slice::<Version>(body).map_err(wrong)?.v {
        0 => return Err(Refused::Wrong("v".into())),
        1 => {}
        _ => return Err(Refused::TooNew),
    }
    let mut unknown = BTreeSet::new();
    let from = &mut serde_json::Deserializer::from_slice(body);
    let message = serde_ignored::deserialize(from, |path| {
        unknown.insert(path.to_string());
    })
    .map_err(wrong)?;
    unknown.remove("v"); // Read above, and a count doesn't keep it
    Ok(Read { message, unknown_fields: !unknown.is_empty() })
}

fn head(app: &str, version: &str) -> Checked {
    rule(is_name(app), "app")?;
    rule(is_version(version), "version")
}

fn day(text: &str) -> Checked {
    rule(Date::parse(text, DAY).is_ok(), "day")
}

fn listed(value: &str, known: &[&str], what: &str) -> Checked {
    rule(is_name(value), what)?;
    if known.contains(&value) { Ok(()) } else { Err(Refused::TooNew) }
}

fn rule(holds: bool, what: &str) -> Checked {
    if holds { Ok(()) } else { Err(Refused::Wrong(what.into())) }
}

fn sized(text: &str, most: usize) -> bool {
    (1..=most).contains(&text.len())
}

pub fn is_name(text: &str) -> bool {
    sized(text, 40) && text.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

pub fn is_version(text: &str) -> bool {
    sized(text, 32) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b".+-_".contains(&b))
}

fn is_hex(text: &str) -> bool {
    text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
