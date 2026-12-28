//! The short text in which a crash is noted until it becomes a report. For what runs while a process is broken, and for the native
//! parts of Apple's systems and Windows, so that none of them needs to know the messages:
//!
//! ```text
//! metrickit SIGSEGV                              what noted it, and the signal or code
//! m 31463836197935... Example                    a file that a place is in: its ID and name. The first one is number 1
//! 1 13004                                        a place: the file's number, and the source's own number for it
//! -                                              a place in no file
//! ```
use crate::messages::{Crash, Mistake, Place};

pub fn read<'a>(mut lines: impl Iterator<Item = &'a str>) -> Option<Crash> {
    let (source, what) = lines.next()?.split_once(' ')?;
    let kind = match what {
        "panic" => "panic",
        "hang" => "hang",
        // The second is how Windows calls it, the third a program that was ended for what a part of the system can't go on with
        "SIGABRT" | "c0000409" | "c000027b" => "abort",
        _ => "fault",
    };
    let mut crash = Crash { source: source.into(), kind, ..Default::default() };
    let mut numbers = vec![];
    let mut stack = vec![];
    for line in lines {
        if let Some((id, name)) = line.strip_prefix("m ").and_then(|line| line.split_once(' ')) {
            numbers.push(crash.module(id, name));
        } else {
            let place = line.split_once(' ').and_then(|(module, at)| {
                Some(Place::code((*numbers.get(module.parse::<usize>().ok()?.checked_sub(1)?)?)?, at.parse().ok()?))
            });
            stack.push(place.unwrap_or(Place::named("", None)));
        }
    }
    crash.errors.push(Mistake { kind: what.into(), stack });
    Some(crash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::Module;

    #[test]
    fn a_note_becomes_a_crash() {
        let text = "metrickit SIGABRT\nm AB12 Example\nm  libsystem.dylib\n1 13004\n-\n2 7\n3 9\n0 1";
        let crash = read(text.lines()).unwrap();
        assert_eq!((crash.source.as_str(), crash.kind), ("metrickit", "abort"));
        let module = |id: Option<&str>, name: &str| Module { id: id.map(Into::into), name: name.into() };
        assert_eq!(crash.modules, [module(Some("ab12"), "Example"), module(None, "libsystem.dylib")]);
        let nowhere = || Place::named("", None);
        let stack = vec![Place::code(0, 13004), nowhere(), Place::code(1, 7), nowhere(), nowhere()];
        assert_eq!(crash.errors, [Mistake { kind: "SIGABRT".into(), stack }]);
        assert_eq!(read("".lines()), None);
    }
}
