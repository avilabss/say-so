//! Reads what Android keeps about how an app ended (`ApplicationExitInfo`). Only places in the code are taken from it: the record
//! also holds the panic's text, paths and the log.
use crate::messages::{Crash, Mistake, Place};

/// Of a native crash: Android's tombstone.proto, of which this needs eight fields. A library that reads all of it would weigh
/// more than the rest of the crate.
pub fn native_crash(record: &[u8]) -> Option<Crash> {
    let thread = number(record, 6)?;
    let signal =
        fields(record).find(|(field, _)| *field == 10).and_then(|(_, signal)| text(signal.bytes()?, 2)).unwrap_or_default();
    let mut crash = Crash {
        source: "android-exit-info".into(),
        kind: if signal == "SIGABRT" { "abort" } else { "fault" },
        ..Default::default()
    };
    let threads = fields(record).filter(|(field, _)| *field == 16).filter_map(|(_, entry)| entry.bytes());
    let failed = threads
        .filter(|entry| number(entry, 1) == Some(thread))
        .find_map(|entry| fields(entry).find(|(field, _)| *field == 2)?.1.bytes())?;
    let mut stack = vec![];
    for (_, frame) in fields(failed).filter(|(field, _)| *field == 4) {
        let frame = frame.bytes()?;
        let (id, file) = (text(frame, 8).unwrap_or_default(), text(frame, 6).unwrap_or_default());
        let function = text(frame, 4).unwrap_or_default();
        // Only a file of code has a build ID. Without one, Android puts plain addresses in place of the file's name and the
        // offset, or it is one of Kotlin's functions, which have a name
        let module = if id.is_empty() { None } else { crash.module(id, file) };
        stack.push(match module {
            Some(module) => Place::code(module, number(frame, 1).unwrap_or(0)),
            None => Place::named(function, None),
        });
    }
    crash.errors.push(Mistake { kind: signal.into(), stack });
    Some(crash)
}

/// Of an app that no longer answered: a text with every thread, of which this reads the one for the screen.
pub fn hang(record: &str) -> Option<Crash> {
    let mut crash = Crash { source: "android-exit-info".into(), kind: "hang", ..Default::default() };
    let lines = record.lines().skip_while(|line| !line.starts_with("\"main\" ")).skip(1).take_while(|line| !line.is_empty());
    let mut stack = vec![];
    for line in lines {
        let line = line.trim_start();
        if let Some((name, place)) = line.strip_prefix("at ").and_then(|line| line.strip_suffix(')')?.split_once('(')) {
            let line = place.rsplit_once(':').and_then(|(_, line)| line.parse().ok());
            stack.push(Place::named(name, line));
        } else if let Some(place) = line.strip_prefix("native: ").and_then(|line| native_place(line, &mut crash)) {
            stack.push(place);
        }
    }
    crash.errors.push(Mistake { kind: "ANR".into(), stack });
    Some(crash)
}

/// `#00 pc 00000000000c5a1c  /apex/com.android.runtime/lib64/bionic/libc.so (syscall+28) (BuildId: 8b1e…)`
fn native_place(line: &str, crash: &mut Crash) -> Option<Place> {
    let (at, rest) = line.split_once(" pc ")?.1.split_once(' ')?;
    let (_, id) = rest.split_once("(BuildId: ")?;
    let file = rest.trim_start().split(" (").next()?;
    Some(Place::code(crash.module(id.strip_suffix(')')?, file)?, u64::from_str_radix(at, 16).ok()?))
}

#[derive(Clone, Copy)]
enum Value<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

impl<'a> Value<'a> {
    fn bytes(self) -> Option<&'a [u8]> {
        if let Value::Bytes(bytes) = self { Some(bytes) } else { None }
    }
}

fn number(message: &[u8], field: u64) -> Option<u64> {
    fields(message).find_map(|(found, value)| match value {
        Value::Number(number) if found == field => Some(number),
        _ => None,
    })
}

fn text(message: &[u8], field: u64) -> Option<&str> {
    str::from_utf8(fields(message).find(|(found, _)| *found == field)?.1.bytes()?).ok()
}

/// The fields of a message in Protocol Buffers' format, until its end or the first mistake
fn fields(mut rest: &[u8]) -> impl Iterator<Item = (u64, Value<'_>)> {
    std::iter::from_fn(move || {
        let key = varint(&mut rest)?;
        let value = match key & 7 {
            0 => Value::Number(varint(&mut rest)?),
            1 => Value::Bytes(rest.split_off(..8)?),
            2 => {
                let len = varint(&mut rest)?;
                Value::Bytes(rest.split_off(..usize::try_from(len).ok()?)?)
            }
            5 => Value::Bytes(rest.split_off(..4)?),
            _ => return None,
        };
        Some((key >> 3, value))
    })
}

fn varint(rest: &mut &[u8]) -> Option<u64> {
    let mut number = 0;
    for shift in (0..64).step_by(7) {
        let byte = *rest.split_off_first()?;
        number |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(number);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::Module;

    fn field(number: u8, bytes: &[u8]) -> Vec<u8> {
        [&[number << 3 | 2][..], &varint(bytes.len() as u64), bytes].concat()
    }

    fn varint(mut number: u64) -> Vec<u8> {
        let mut bytes = vec![];
        while number >= 0x80 {
            bytes.push(number as u8 | 0x80);
            number >>= 7;
        }
        bytes.push(number as u8);
        bytes
    }

    fn entry(thread: u64, frames: &[Vec<u8>]) -> Vec<u8> {
        let frames: Vec<u8> = frames.iter().flat_map(|frame| field(4, frame)).collect();
        // Field 16 doesn't fit the one byte of `field`
        let entry = [vec![1 << 3], varint(thread), field(2, &frames)].concat();
        [varint(16 << 3 | 2), varint(entry.len() as u64), entry].concat()
    }

    fn frame(at: u64, function: &str, file: &str, id: &str) -> Vec<u8> {
        [vec![1 << 3], varint(at), field(4, function.as_bytes()), field(6, file.as_bytes()), field(8, id.as_bytes())].concat()
    }

    #[test]
    fn a_native_crash_gives_places_and_nothing_else() {
        let record = [
            vec![6 << 3, 7],
            field(10, &field(2, b"SIGSEGV")),
            field(14, b"cannot open /home/someone/private.pdf"),
            entry(3, &[frame(1, "", "/x/other.so", "aa")]),
            entry(
                7,
                &[
                    frame(130764, "core::go", "/data/app/~~x==/base.apk!libcore.so", "D29B"),
                    frame(5, "a.b.c", "/data/app/~~x==/oat/arm64/base.odex", ""),
                    frame(0x7f12345678, "", "<unknown>", ""),
                    frame(9, "", "<anonymous:7f12345000>", ""),
                    frame(9, "", "/storage/emulated/0/private.pdf", ""),
                ],
            ),
        ]
        .concat();
        let named = |name: &str| Place::named(name, None);
        let expected = Crash {
            source: "android-exit-info".into(),
            kind: "fault",
            modules: vec![Module { id: Some("d29b".into()), name: "libcore.so".into() }],
            errors: vec![Mistake {
                kind: "SIGSEGV".into(),
                stack: vec![Place::code(0, 130764), named("a.b.c"), named(""), named(""), named("")],
            }],
        };
        assert_eq!(native_crash(&record), Some(expected));
        for end in 0..record.len() {
            native_crash(&record[..end]); // Cut off anywhere, it doesn't panic
        }
    }

    #[test]
    fn a_hang_gives_the_screens_thread() {
        let record = r#"
----- pid 1 at 2026-12-28 -----
"Signal Catcher" daemon prio=10 tid=6 Runnable
  at not.this.one(Main.kt:1)

"main" prio=5 tid=1 Sleeping
  | group="main" sCount=1
  native: #00 pc 00000000000c5a1c  /apex/com.android.runtime/lib64/bionic/libc.so (syscall+28) (BuildId: 8b1e)
  at java.lang.Thread.sleep(Native method)
  - sleeping on <0x0d3f> (a java.lang.Object)
  at a.b.c(SourceFile:12)

"other" prio=5
  at not.this.one(Main.kt:1)
"#;
        let crash = hang(record).unwrap();
        assert_eq!(crash.modules, [Module { id: Some("8b1e".into()), name: "libc.so".into() }]);
        let named = |name: &str, line| Place::named(name, line);
        assert_eq!(
            crash.errors[0].stack,
            [Place::code(0, 0xc5a1c), named("java.lang.Thread.sleep", None), named("a.b.c", Some(12))]
        );
    }
}
