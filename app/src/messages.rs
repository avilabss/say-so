//! What is sent. docs/messages.md is the rule, the samples in messages/ are the test.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The server takes 64 KB. A note can become 24 KB, if each of its 4,000 bytes needs six in JSON
const MOST_BYTES: usize = 40_000;
const MOST_NOTE: usize = 4000;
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used: Option<BTreeMap<String, &'static str>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub v: u8,
    pub id: String,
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
    pub kind: String,
    pub day: String,
    pub times: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<Module>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<Mistake>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Module {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mistake {
    #[serde(rename = "type")]
    pub kind: String,
    pub stack: Vec<Place>,
}

/// Either `module` and `at`, or `name` and perhaps `line`. Not an enum, as serde would need ten times the code to read that
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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
    pub source: &'static str,
    pub kind: &'static str,
    pub modules: Vec<Module>,
    pub errors: Vec<Mistake>,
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

impl Message {
    /// Makes everything fit the limits: the server refuses for good what doesn't.
    pub fn fit(&mut self) {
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
        while self.text().len() > MOST_BYTES {
            for error in &mut self.errors {
                error.stack.truncate(error.stack.len() * 3 / 4);
            }
        }
    }

    /// False if there is nothing in it.
    pub fn set_note(&mut self, note: &str) -> bool {
        self.note = Some(cut(note.trim(), MOST_NOTE)).filter(|note| !note.is_empty());
        self.note.is_some()
    }

    pub fn text(&self) -> String {
        serde_json::to_string(self).expect("plain data")
    }

    /// For people
    pub fn pretty(&self) -> String {
        serde_json::to_string_pretty(self).expect("plain data")
    }

    pub fn is_same_crash(&self, other: &Message) -> bool {
        let same = |message: &Message| Message { id: String::new(), day: String::new(), times: 0, note: None, ..message.clone() };
        same(self) == same(other)
    }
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
    fn a_report_that_was_stored_is_sent_unchanged() {
        for file in std::fs::read_dir("../messages/v1/report/accepted").unwrap() {
            let text = std::fs::read(file.unwrap().path()).unwrap();
            let sample: Value = serde_json::from_slice(&text).unwrap();
            if sample.get("later").is_some() {
                continue; // From an app of the future
            }
            let message: Message = serde_json::from_slice(&text).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&message.text()).unwrap(), sample);
        }
    }

    #[test]
    fn everything_is_cut_to_what_the_server_takes() {
        let mut message: Message = serde_json::from_value(sample("report/accepted/android-fault")).unwrap();
        let place = Place::named(&"é".repeat(300), Some(1));
        message.errors = vec![Mistake { kind: "x".repeat(200), stack: vec![place; 200] }; 6];
        message.device = Some(String::new());
        message.fit();
        assert!(message.set_note(&"\u{1}é".repeat(4000)));
        assert!(message.text().len() < 64 << 10);
        assert_eq!((message.errors.len(), message.errors[0].kind.len(), message.device.as_ref()), (4, 128, None));
        assert!(message.note.as_ref().unwrap().len() <= 4000);
        assert!(!message.set_note(" \n"));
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
