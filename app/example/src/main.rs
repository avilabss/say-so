//! An app in a terminal, on Linux and Windows. Run it with SAY_SO_SERVER set to the address of a server that knows "example" 1.4.0.
use say_so::{App, Report, Reporting, SaySo};
use std::error::Error;
use std::io::{self, Write};
use std::sync::Arc;

const HELP: &str = "scan, export                      use a feature
count yes|no, example             may it count you, and what would it send
reports ask|always|never          what happens after a crash
problem TEXT                      describe a problem and send it
panic, fault, nowhere, overflow, abort: crash
quit";

fn main() -> Result<(), Box<dyn Error>> {
    let folder =
        std::env::var("SAY_SO_FOLDER").unwrap_or_else(|_| std::env::temp_dir().join("say-so-example").to_string_lossy().into());
    let app = App {
        server: std::env::var("SAY_SO_SERVER")?,
        name: "example".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        build: "1".into(),
    };
    #[cfg(windows)]
    let platform = say_so::Windows;
    #[cfg(target_os = "linux")]
    let platform = say_so::Linux::new();
    let say_so = SaySo::start(app, folder, Arc::new(platform));

    if say_so.should_ask_first() {
        println!("(asked before anything else, as the last starts failed)");
    }
    if let Some(report) = say_so.crash_to_ask_about() {
        println!("The app stopped unexpectedly last time. This report says where:");
        ask_to_send(&say_so, &report, "Send it? yes, no, or yes and a sentence")?;
    }
    say_so.clone().came_to_front();

    println!("{HELP}");
    loop {
        if say_so.should_ask_to_count() {
            println!("May we count that you use this app? Answer with: count yes, or: count no");
        }
        let line = ask("")?;
        match line.split_once(' ').unwrap_or((&line, "")) {
            ("scan" | "export", _) => {
                say_so.used(&line);
                say_so.finished_a_task();
            }
            ("count", answer) => tell_if_lost(say_so.clone().set_counts(answer == "yes")),
            ("example", _) => println!("{}", say_so.example_count()),
            ("reports", "ask") => tell_if_lost(say_so.set_reporting(Reporting::Ask)),
            ("reports", "always") => tell_if_lost(say_so.set_reporting(Reporting::Always)),
            ("reports", "never") => tell_if_lost(say_so.set_reporting(Reporting::Never)),
            ("problem", text) => {
                if let Some(report) = say_so.describe_problem(text) {
                    ask_to_send(&say_so, &report, "Send this? yes or no")?;
                }
            }
            ("quit", _) => return Ok(()),
            (how, _) => example_library::crash(how),
        }
    }
}

fn ask_to_send(say_so: &Arc<SaySo>, report: &Report, question: &str) -> io::Result<()> {
    println!("{}", report.text);
    match ask(question)?.strip_prefix("yes") {
        Some(note) => {
            say_so.clone().send_report(&report.id, Some(note.into()));
            println!("Sent. To have it deleted, tell us its number: {}", report.id);
        }
        None => say_so.discard_report(&report.id),
    }
    Ok(())
}

fn tell_if_lost(is_kept: bool) {
    if !is_kept {
        println!("That couldn't be saved. Is the disk full?");
    }
}

fn ask(question: &str) -> io::Result<String> {
    print!("{question}> ");
    io::stdout().flush()?;
    let mut line = String::new();
    match io::stdin().read_line(&mut line)? {
        0 => Ok("quit".into()),
        _ => Ok(line.trim().to_owned()),
    }
}
