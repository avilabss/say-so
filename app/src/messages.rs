//! What is sent. docs/messages.md is the rule, the samples in messages/ are the test.
use serde::{Deserialize, Serialize, Serializer};

/// Of all but the note. The server takes 64 KB, and a note can become 24, if each of its 4,000 bytes needs six in JSON
const MOST_BYTES: usize = 39_000;
pub const MOST_NOTE: usize = 4000;
const MOST_ERRORS: usize = 4;
pub const MOST_PLACES: usize = 128;
pub const MOST_MODULES: usize = 64;

#[derive(Debug, Serialize)]
pub struct Count {
    pub v: u8,
    pub app: String,
    pub version: String,
    pub system: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_version: Option<String>,
    pub day: String,
    pub first: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "as_map")]
    pub used: Option<Vec<(String, &'static str)>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
}

fn as_map<S: Serializer>(used: &Option<Vec<(String, &'static str)>>, to: S) -> Result<S::Ok, S::Error> {
    to.collect_map(used.iter().flatten().map(|(feature, times)| (feature, times)))
}

/// A report, as it is kept until it goes out
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub kind: String,
    pub day: String,
    pub times: u32,
    pub note: Option<String>,
    /// All else, as the inside of a JSON object. Nothing here ever looks into it again
    pub details: String,
}

/// What doesn't change once it is noted
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct Details {
    pub v: u8,
    pub app: String,
    pub version: String,
    pub build: String,
    pub system: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub arch: String,
    pub lib: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<Module>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<Mistake>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct Module {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct Mistake {
    #[serde(rename = "type")]
    pub kind: String,
    pub stack: Vec<Place>,
}

/// Either `module` and `at`, or `name` and perhaps `line`
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct Place {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    module: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    line: Option<u32>,
}

impl Place {
    pub fn code(module: usize, at: u64) -> Place {
        Place { module: Some(module), at: Some(at), ..Default::default() }
    }

    /// Without a name it is in no file, or in one that nobody knows.
    pub fn named(name: &str, line: Option<u32>) -> Place {
        let name = if name.is_empty() { "unknown".into() } else { cut(name, 256) };
        Place { name: Some(name), line: line.filter(|line| *line > 0), ..Default::default() }
    }
}

/// What happened, before it is known who sends it
#[derive(Debug, Default, PartialEq)]
pub struct Crash {
    pub source: String,
    pub kind: &'static str,
    pub modules: Vec<Module>,
    pub errors: Vec<Mistake>,
}

/// The kind of crash, by its signal's name or code.
pub fn kind_of(what: &str) -> &'static str {
    match what {
        "panic" => "panic",
        "hang" => "hang",
        // The second is how Windows calls it, the third what it does when a part of the system can't go on
        "SIGABRT" | "c0000409" | "c000027b" => "abort",
        _ => "fault",
    }
}

impl Crash {
    /// The number of a module, which is added if it is new. None if there are too many already.
    pub fn module(&mut self, id: &str, path: &str) -> Option<usize> {
        // Only the file's name: its folder can hold a person's. In "base.apk!libcore.so" it is the part after the mark
        let name = cut(path.rsplit(['/', '\\', '!']).next().unwrap_or_default(), 128);
        // Android's names for memory without a file hold an address
        let name = if name.starts_with(['<', '[']) { String::new() } else { name };
        let id =
            Some(id.to_ascii_lowercase()).filter(|id| (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()));
        let module = Module { id, name: if name.is_empty() { "unknown".into() } else { name } };
        if let Some(known) = self.modules.iter().position(|known| *known == module) {
            return Some(known);
        }
        (self.modules.len() < MOST_MODULES).then(|| {
            self.modules.push(module);
            self.modules.len() - 1
        })
    }
}

impl Details {
    /// As JSON, with everything made to fit the limits: the server refuses for good what doesn't.
    pub fn fit(mut self) -> String {
        for text in [&mut self.system_version, &mut self.device] {
            *text = text.take().map(|text| cut(&text, 64)).filter(|text| !text.is_empty());
        }
        self.errors.truncate(MOST_ERRORS);
        for error in &mut self.errors {
            // A name or a code. Where there is a space or a slash, somebody passed a message
            let name = error.kind.split([' ', '/', '\\']).next().unwrap_or_default();
            error.kind = if name.is_empty() { "unknown".into() } else { cut(name, 128) };
            error.stack.truncate(MOST_PLACES);
        }
        loop {
            let text = json(&self);
            if text.len() <= MOST_BYTES {
                return text[1..text.len() - 1].to_owned();
            }
            for error in &mut self.errors {
                error.stack.truncate(error.stack.len() * 3 / 4);
            }
        }
    }
}

impl Message {
    /// False if there is nothing in it.
    pub fn set_note(&mut self, note: &str) -> bool {
        let note = cut(note.trim(), MOST_NOTE);
        let has_text = !note.is_empty();
        if has_text {
            self.note = Some(note);
        }
        has_text
    }

    /// What is sent
    pub fn text(&self) -> String {
        let Message { id, kind, day, times, note, details } = self;
        let note = note.as_ref().map(|note| format!(r#""note":{},"#, json(note))).unwrap_or_default();
        format!(r#"{{"id":"{id}","kind":"{kind}","day":"{day}","times":{times},{note}{details}}}"#)
    }

    pub fn is_same_crash(&self, other: &Message) -> bool {
        (&self.kind, &self.details) == (&other.kind, &other.details)
    }
}

pub fn json(what: &impl Serialize) -> String {
    serde_json::to_string(what).expect("plain data")
}

/// The same JSON for people, with each value on a line of its own. serde_json would do it by making all its code for every
/// message a second time.
pub fn pretty(json: &str) -> String {
    let (mut pretty, mut depth, mut in_text, mut is_escaped) = (String::new(), 0, false, false);
    for c in json.chars() {
        let breaks = !in_text && matches!(c, '}' | ']');
        if breaks {
            depth -= 1;
            if pretty.ends_with(['{', '[']) {
                pretty.push(c);
                continue;
            }
        }
        if !in_text && (breaks || pretty.ends_with(['{', '[', ','])) {
            pretty.push('\n');
            pretty.extend(std::iter::repeat_n("  ", depth));
        }
        pretty.push(c);
        match c {
            '"' if !is_escaped => in_text = !in_text,
            '{' | '[' if !in_text => depth += 1,
            ':' if !in_text => pretty.push(' '),
            _ => {}
        }
        is_escaped = c == '\\' && !is_escaped;
    }
    pretty
}

/// A version as the messages allow it. An odd character must not make the server refuse all that an app sends.
pub fn version(text: &str) -> String {
    let text: String =
        text.chars().take(32).map(|c| if c.is_ascii_alphanumeric() || ".+-_".contains(c) { c } else { '-' }).collect();
    if text.is_empty() { "unknown".into() } else { text }
}

fn cut(text: &str, most: usize) -> String {
    text[..text.floor_char_boundary(most)].to_owned()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::Value;

    pub fn sample(name: &str) -> Value {
        serde_json::from_slice(&std::fs::read(format!("../messages/v1/{name}.json")).unwrap()).unwrap()
    }

    #[test]
    fn reports_are_like_the_samples() {
        for file in std::fs::read_dir("../messages/v1/report/accepted").unwrap() {
            let sample: Value = serde_json::from_slice(&std::fs::read(file.unwrap().path()).unwrap()).unwrap();
            if sample.get("later").is_some() {
                continue; // From an app of the future
            }
            let text = |name: &str| sample[name].as_str().unwrap().to_owned();
            let message = Message {
                id: text("id"),
                kind: text("kind"),
                day: text("day"),
                times: sample["times"].as_u64().unwrap() as u32,
                note: sample.get("note").map(|_| text("note")),
                details: serde_json::from_value::<Details>(sample.clone()).unwrap().fit(),
            };
            assert_eq!(serde_json::from_str::<Value>(&message.text()).unwrap(), sample);
            assert_eq!(serde_json::from_str::<Value>(&pretty(&message.text())).unwrap(), sample);
        }
    }

    #[test]
    fn everything_is_cut_to_what_the_server_takes() {
        let mut details: Details = serde_json::from_value(sample("report/accepted/android-fault")).unwrap();
        let place = Place::named(&"é".repeat(300), Some(1));
        details.errors = vec![Mistake { kind: "x".repeat(200), stack: vec![place; 200] }; 6];
        details.device = Some(String::new());
        let mut message = Message {
            id: "0".repeat(32),
            kind: "exception".into(),
            day: "2026-12-27".into(),
            times: u32::MAX,
            note: None,
            details: details.fit(),
        };
        assert!(message.set_note(&"\u{1}é".repeat(4000)));
        assert!(message.text().len() < 64 << 10);
        let sent: Value = serde_json::from_str(&message.text()).unwrap();
        assert_eq!((sent["errors"].as_array().unwrap().len(), sent.get("device")), (4, None));
        assert_eq!(sent["errors"][0]["type"].as_str().unwrap().len(), 128);
        assert!(message.note.as_ref().unwrap().len() <= 4000);
        assert!(!message.set_note(" \n"));
    }

    #[test]
    fn people_can_read_it() {
        let text = r#"{"note":"a \"{b}\", c\\","first":[],"at":[{"x":1},2]}"#;
        let value: Value = serde_json::from_str(text).unwrap();
        let lines = "{\n  \"note\": \"a \\\"{b}\\\", c\\\\\",\n  \"first\": [],\n  \"at\": [\n    {\n      \"x\": 1\n    },\n    2\n  ]\n}";
        assert_eq!(pretty(text), lines);
        assert_eq!(serde_json::from_str::<Value>(lines).unwrap(), value);
    }

    #[test]
    fn a_module_is_named_without_its_folder() {
        let mut crash = Crash::default();
        assert_eq!(crash.module("AB12", "/home/someone/base.apk!libcore.so"), Some(0));
        assert_eq!(crash.module("ab12", "/elsewhere/libcore.so"), Some(0));
        assert_eq!(crash.module("no id", ""), Some(1));
        assert_eq!(crash.module("no id", "<anonymous:7f12345000>"), Some(1));
        assert_eq!(crash.modules[1], Module { id: None, name: "unknown".into() });
    }

    #[test]
    fn versions_are_made_to_fit() {
        assert_eq!(version("1.4.0 (beta)"), "1.4.0--beta-");
        assert_eq!(version(""), "unknown");
    }
}
