//! From a report's positions to names, and from those to the problem that it is about.
use crate::messages::Report;
use crate::symbols::{Found, Symbols, Table};
use aws_lc_rs::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// So many functions of our own code make a problem. Fewer would throw different ones together, more would tell the same
/// one apart by where it was called from
const TELLING: usize = 5;

/// Enough to see how the program got there, in an issue
const SHOWN: usize = 20;

/// One error of a report, readable
#[derive(Debug, Serialize, Deserialize)]
pub struct Named {
    #[serde(rename = "type")]
    pub kind: String,
    pub stack: Vec<Spot>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Spot {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    pub origin: Origin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// Written by us
    Ours,
    /// In the program we built, but from a library
    Library,
    /// Not in our symbols, so this may be a sender's invention
    Unknown,
}

/// What reports have in common
#[derive(Debug, PartialEq)]
pub struct Problem {
    pub id: String,
    pub title: String,
    /// `title` and `stack` hold only what our own symbols say. A sender can choose among those words but not write any
    pub named: bool,
    /// Our own part of the program, a function on each line
    pub stack: String,
}

/// Names for all places that our symbols know
pub fn look_up(symbols: &Symbols, report: &Report) -> Vec<Named> {
    let mapping = symbols.mapping(&report.app, &report.version, &report.build);
    let mut programs: HashMap<usize, Option<Table>> = HashMap::new();
    let errors = report.errors.iter().flatten().map(|error| {
        let mut stack = vec![];
        for (i, place) in error.stack.iter().enumerate() {
            let (found, module, unknown) = match (place.module, place.at, &place.name) {
                (Some(module), Some(at), _) => {
                    let Some(known) = report.modules.get(module) else { continue };
                    let program = programs.entry(module).or_insert_with(|| symbols.program(known.id.as_deref()?));
                    let at = if is_return_address(report, &error.kind, i) { at.saturating_sub(1) } else { at };
                    (program.as_ref().map(|program| program.at(at)).unwrap_or_default(), Some(&known.name), format!("{at:#x}"))
                }
                (_, _, Some(name)) => {
                    (mapping.as_ref().map(|names| names.method(name, place.line)).unwrap_or_default(), None, name.clone())
                }
                _ => continue,
            };
            if found.is_empty() {
                stack.push(Spot {
                    name: unknown,
                    file: None,
                    line: place.line,
                    module: module.cloned(),
                    origin: Origin::Unknown,
                });
            }
            stack.extend(found.into_iter().map(|found| {
                let origin = if is_library(&found) { Origin::Library } else { Origin::Ours };
                // Without its folders, which can name whoever built it
                let file = found.file.map(|file| file.rsplit(['/', '\\']).next().unwrap_or_default().to_owned());
                Spot { name: found.function, file, line: found.line, module: module.cloned(), origin }
            }));
        }
        if report.source == "panic-hook" {
            pass_over_hook(&mut stack);
        }
        let kind = mapping.as_ref().and_then(|names| names.class(&error.kind)).unwrap_or_else(|| error.kind.clone());
        Named { kind, stack }
    });
    errors.collect()
}

/// Our hook that noted the panic comes first. Its functions can be merged into others and then lack the name of their crate.
fn pass_over_hook(stack: &mut [Spot]) {
    if let Some(panic) = stack.iter().position(|spot| spot.name.contains("panic_with_hook")) {
        stack[..panic].iter_mut().for_each(|spot| spot.origin = Origin::Library);
    }
}

/// Whether a place is the instruction after the one that was running: docs/messages.md, "What `at` counts from".
fn is_return_address(report: &Report, error: &str, place: usize) -> bool {
    match report.source.as_str() {
        "android-exit-info" => false,
        "metrickit" if report.kind == "hang" => false,
        "panic-hook" => true,
        // The processor itself notices these two, at the instruction. All others are thrown by a call
        "dotnet" => place > 0 || !matches!(error, "System.NullReferenceException" | "System.DivideByZeroException"),
        _ => place > 0,
    }
}

fn is_library(found: &Found) -> bool {
    // By where they lay when they were built: Rust's own, packages of Cargo, .NET's own, and what Swift's compiler wrote
    const FOLDERS: [&str; 6] =
        ["/rustc/", "/library/std/src/", "/registry/src/", "/git/checkouts/", "/_/src/", "<compiler-generated>"];
    // Systems and tools whose names give them away, among them the parts of Say So in the app
    const NAMES: [&str; 13] = [
        "android.",
        "androidx.",
        "com.android.",
        "com.google.",
        "com.sun.jna.",
        "dalvik.",
        "java.",
        "javax.",
        "kotlin.",
        "kotlinx.",
        "say_so::",
        "sayso.",
        "uniffi.",
    ];
    let name = found.function.trim_start_matches('<');
    // R8 puts such classes between ours, with numbers that change
    if NAMES.iter().any(|start| name.starts_with(start)) || name.contains("$$ExternalSynthetic") {
        return true;
    }
    match &found.file {
        Some(file) => {
            let file = file.replace('\\', "/");
            let own_part = file.rsplit('/').next().is_some_and(|name| name.starts_with("SaySo"));
            own_part || FOLDERS.iter().any(|folder| file.contains(folder))
        }
        // What the compiler added has neither. Kotlin's names can come without a file
        None => found.line.is_none(),
    }
}

/// None if nothing in it is from our own code: that may change once the symbols are here.
pub fn problem(report: &Report, errors: &[Named]) -> Option<Problem> {
    let mut ours: Vec<&Spot> = errors.iter().flat_map(|error| &error.stack).filter(|spot| spot.origin == Origin::Ours).collect();
    // A function that calls itself does so to another depth each time
    ours.dedup_by(|next, last| next.name == last.name);
    let first = ours.first()?;
    let telling: Vec<&str> = ours.iter().take(TELLING).map(|spot| spot.name.as_str()).collect();
    let lines: Vec<String> = ours.iter().take(SHOWN).map(|spot| line(spot)).collect();
    Some(Problem {
        id: name_for(report, &telling),
        title: format!("{} in {}", report.kind, first.name),
        named: true,
        stack: lines.join("\n"),
    })
}

/// For a report that stays without names. Positions differ in every version, so only the files count.
pub fn nameless_problem(report: &Report, errors: &[Named]) -> Problem {
    let error = errors.first();
    let kind = error.map_or("", |error| &error.kind);
    let spots = || error.iter().flat_map(|error| &error.stack);
    let place = |spot: &Spot| spot.module.clone().unwrap_or_else(|| spot.name.clone());
    let mut telling = vec![kind.to_owned()];
    telling.extend(spots().take(TELLING).map(place));
    Problem {
        id: name_for(report, &telling.iter().map(String::as_str).collect::<Vec<_>>()),
        title: match spots().next() {
            Some(first) => format!("{} {kind} in {}", report.kind, place(first)),
            None => format!("{} {kind}", report.kind),
        },
        named: false,
        stack: spots().take(SHOWN).map(line).collect::<Vec<_>>().join("\n"),
    }
}

/// The same for the same problem after a restored backup too, so that the issues still fit
fn name_for(report: &Report, telling: &[&str]) -> String {
    let all = [&[report.app.as_str(), report.kind.as_str()], telling].concat().join("\n");
    digest(&SHA256, all.as_bytes()).as_ref()[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn line(spot: &Spot) -> String {
    match (&spot.file, spot.line) {
        (Some(file), Some(line)) => format!("{} ({file}:{line})", spot.name),
        (None, Some(line)) => format!("{} (line {line})", spot.name),
        _ => match &spot.module {
            Some(module) => format!("{} ({module})", spot.name),
            None => spot.name.clone(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::path::Path;

    /// Of fixtures/example.so
    const ID: &str = "3f408376618e36829ccf19f6a0c6e1e04002c49a";
    /// In it: where `stops` writes, and the two places in `calls` that it returns to
    const STOPS: u64 = 0x320;
    const FIRST: u64 = 0x334;
    const SECOND: u64 = 0x33d;

    fn symbols() -> (tempfile::TempDir, Symbols) {
        let folder = tempfile::tempdir().unwrap();
        let symbols = Symbols::open(folder.path().into()).unwrap();
        for file in ["fixtures/example.so", "fixtures/mapping.txt"] {
            symbols.add(Path::new(file), "example", "1.4.0", "412").unwrap();
        }
        (folder, symbols)
    }

    fn report(source: &str, kind: &str, stack: Value) -> Report {
        let message = json!({
            "v": 1, "id": "0".repeat(32), "app": "example", "version": "1.4.0", "build": "412", "system": "linux", "arch": "x86_64",
            "lib": "0.1.0", "source": source, "kind": kind, "day": "2026-12-28", "times": 1,
            "modules": [{ "id": ID, "name": "example.so" }, { "id": "ff", "name": "libc.so.6" }],
            "errors": [{ "type": "a.d", "stack": stack }],
        });
        Report::read(message.to_string().as_bytes()).ok().unwrap().message
    }

    fn at(position: u64) -> Value {
        json!({ "module": 0, "at": position })
    }

    fn lines(symbols: &Symbols, report: &Report) -> Vec<String> {
        look_up(symbols, report)[0].stack.iter().map(line).collect()
    }

    #[test]
    fn a_place_after_the_first_is_looked_up_in_the_call_before_it() {
        let (_folder, symbols) = symbols();
        let stack = json!([at(STOPS), at(FIRST), { "module": 1, "at": 0x7d340 }]);
        let names = lines(&symbols, &report("signal", "fault", stack));
        assert_eq!(names, ["stops (example.c:4)", "calls (example.c:8)", "0x7d33f (libc.so.6)"]);
        // Android has moved them back already, so here the second is the next line
        let names = lines(&symbols, &report("android-exit-info", "fault", json!([at(STOPS), at(FIRST)])));
        assert_eq!(names, ["stops (example.c:4)", "calls (example.c:9)"]);
    }

    #[test]
    fn what_r8_replaced_gets_its_name_back() {
        let (_folder, symbols) = symbols();
        let stack = json!([{ "name": "a.b.c", "line": 2 }, { "name": "android.os.Handler.dispatchMessage", "line": 9 }]);
        let report = report("kotlin", "exception", stack);
        let named = look_up(&symbols, &report);
        assert_eq!(named[0].kind, "example.BrokenFile");
        assert_eq!(line(&named[0].stack[0]), "example.MainActivity.opens (MainActivity.kt:41)");
        assert_eq!(named[0].stack[1].origin, Origin::Unknown);
        let problem = problem(&report, &named).unwrap();
        assert_eq!(problem.title, "exception in example.MainActivity.opens");
        assert!(!problem.stack.contains("dispatchMessage"));
    }

    #[test]
    fn the_way_there_makes_the_problem_and_not_its_lines_or_depth() {
        let (_folder, symbols) = symbols();
        let id = |stack| {
            let report = report("signal", "fault", stack);
            problem(&report, &look_up(&symbols, &report)).unwrap().id
        };
        let usual = id(json!([at(STOPS), at(FIRST)]));
        assert_eq!(usual, id(json!([at(STOPS), at(SECOND), { "module": 1, "at": 7 }])));
        assert_eq!(usual, id(json!([at(STOPS), at(FIRST), at(FIRST), at(SECOND)])));
        assert_ne!(usual, id(json!([at(STOPS)])));
    }

    #[test]
    fn a_senders_words_are_never_ours() {
        let (_folder, symbols) = symbols();
        let invented = json!([{ "name": "a.b.buy-pills", "line": 1 }, { "name": "example.MainActivity.evil", "line": 1 }]);
        let report = report("kotlin", "exception", invented);
        let named = look_up(&symbols, &report);
        assert_eq!(problem(&report, &named), None);
        assert!(!nameless_problem(&report, &named).named);
    }

    #[test]
    fn the_hook_that_notes_a_panic_is_not_where_it_happened() {
        let ours = |name: &str| Spot { name: name.into(), file: None, line: Some(1), module: None, origin: Origin::Ours };
        let mut stack = ["note_it", "std::panicking::panic_with_hook", "example::crash"].map(ours);
        pass_over_hook(&mut stack);
        assert_eq!(stack.iter().position(|spot| spot.origin == Origin::Ours), Some(1));
    }

    #[test]
    fn libraries_are_known_by_where_they_lay() {
        for (function, file, library) in [
            ("core::panicking::panic_fmt", "/rustc/4a4ef493/library/core/src/panicking.rs", true),
            ("serde::de::read", "C:\\Users\\me\\.cargo\\registry\\src\\index-1\\serde-1.0\\src\\de.rs", true),
            ("say_so::catch::note_it", "/src/say-so/app/src/catch/mod.rs", true),
            ("Example_SaySoWindows__Threw", "C:\\src\\SaySoWindows.cs", true),
            ("specialized Array.subscript.getter", "/<compiler-generated>", true),
            ("EmptyList$$ExternalSyntheticBUOutline0.invoke", "EmptyList.java", true),
            ("example::main", "/home/me/example/src/main.rs", false),
        ] {
            assert_eq!(
                is_library(&Found { function: function.into(), file: Some(file.into()), line: Some(1) }),
                library,
                "{function}"
            );
        }
        assert!(is_library(&Found { function: "main".into(), file: None, line: None }));
    }
}
