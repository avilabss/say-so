# The messages

What an app sends and what the server answers. Installed apps send these for years, so this page and the samples in
[`messages/`](../messages) decide, not the code: the app and the server are each tested against the samples.

## Rules for both

- `POST` with a JSON object in UTF-8 and `Content-Type: application/json`. Every name appears once, also inside `used`. A missing
  value is left out and never `null`. `v`, `times`, `module`, `at` and `line` are whole numbers, `again` is `true`, all other values are text.
  Sizes are in bytes.
- `v` is the version of the format, now 1. A new optional field or a new listed value keeps it, any other change raises it.
- The server ignores a field it doesn't know, never stores it, and raises an alarm. It understands every `v` ever released
  and is updated before any app that sends something new.
- The app sends its own fixed `User-Agent`, no cookies and no `Accept-Language`. The server hands out no TLS tickets.
- `app` and names of features: 1 to 40 of `a-z 0-9 _ -`. `version` and `build`: 1 to 32 of `A-Z a-z 0-9 . + - _`, but not
  `other`: the server counts versions that it doesn't know under that.
- `system`: `android`, `ios`, `ipados`, `linux`, `macos`, `windows`.
- `system`, `arch`, `source` and `kind` can get new values, written like `app`. One the server doesn't know yet is no mistake: it answers
  as to an unknown app. The values of `first` and `used` are fixed.
- Days are written `2026-12-28` and are days in UTC.

## `POST /count`: used today

At most 4,096 bytes. Sent when the app comes to the front, at most once a day, and only after a yes. Should `used` make it longer
than that, or than there is room to add `again`, the app leaves out all of `used`: a part of it would look like the whole.

| Field | | Meaning |
|---|---|---|
| `v`, `app`, `version`, `system` | always | |
| `system_version` | optional | The main version only, 1 to 99. Never on Linux. Rare values point at one person |
| `day` | always | Today, as the app believes it |
| `first` | always, may be empty | `week`: first time since Monday. `month`: first time this month. `ever`: first time on this installation, and then with the other two |
| `used` | optional | The features used on the last earlier day of use: `1`, `2-5`, `6-20` or `21+` times. Empty when none was used. Left out when there was no such day, it was already told, or the app had another version then |
| `again` | optional, `true` | An earlier try was sent in full or in part and no answer came, so this may be a double. Stays in every later message, whatever its day, until one is answered with 2xx, 400 or 413 |

The server counts only on its own current day. For any other day it answers 409 with its own. If that is the day on which it last
counted this installation, the app is done: resending would count it twice. Otherwise the app works `first` out again for that day
and resends once.

## `POST /report`: something went wrong

At most 65,536 bytes. Sent only after the person saw it, or chose to always send. An app whose report is longer leaves out the last
places of each stack until it fits.

| Field | | Meaning |
|---|---|---|
| `v`, `app`, `version`, `system` | always | |
| `id` | always | 32 of `0-9 a-f`, random, new for each report. A resend keeps it, and is the same to the byte: from the first try on, a report never changes |
| `build` | always | |
| `system_version` | optional | At most 64 bytes |
| `device` | optional | The model, at most 64 bytes |
| `arch` | always | `aarch64`, `arm`, `x86`, `x86_64` |
| `lib` | always | The version of the library in the app, written like `version` |
| `source` | always | Who recorded it, see below |
| `kind` | always | `panic`, `exception`, `fault`, `abort`, `hang`, or `problem` when a person wrote it |
| `day` | always | When it happened, by the device's clock |
| `times` | always | How often it happened before the first try, 1 to 4,294,967,295. Once more after that is a new report |
| `modules` | optional | At most 64 program files: `id` (optional) is at most 64 of `0-9 a-f`: the build ID of an ELF file, the UUID of an Apple one, on Windows the PDB's GUID as it is printed and then its age in hex. `name` is the file's name without folders, at most 128 bytes. On Windows it is the PDB's, except from `windows-event-log`, which knows the program file's name and no ID |
| `errors` | always, but never with `problem` | 1 to 4. `errors[0]` is what happened, each next one the cause of the one before. `type` is the name of the signal or exception, or a code, never its message: at most 128 bytes without spaces and slashes. `stack` is at most 128 places, may be empty, and starts where it stopped |
| `note` | always with `problem`, else optional | What the person wrote, 1 to 4,000 bytes. The only free text |

`version`, `build`, `system_version` and `device` are those of the moment it happened. A stored report is sent as it was written, even by
a newer app. A place in `stack` is one of

- `{"module":0,"at":130764}`: the module's place in `modules`, and the number its source gave, unchanged. It is below 2^53,
  as many readers of JSON know no larger whole numbers;
- `{"name":"a.b.c","line":12}`: a function by its name in the shipped app, at most 256 bytes. `line` is optional, 1 to 4,294,967,295.
  A place that belongs to no file is `{"name":"unknown"}`, so that the others keep their position.

Nothing here is copied from a text that the app or the system wrote for people, as those hold names of files, computers and persons. The
server can't check that, so whoever writes the part for a system has to.

### What `at` counts from

| `source` | `at` | The places after the first |
|---|---|---|
| `android-exit-info` | The record's `rel_pc`: the ELF file's own address | Already moved back into the call |
| `metrickit` | `offsetIntoBinaryTextSegment`: from the start of the image | Return addresses, in a `hang` already moved back into the call |
| `panic-hook` | The ELF file's own address on Android and Linux. On Windows from the start of the image. The first places are the hook and Rust's panic | Return addresses, the first too |
| `signal` | The ELF file's own address. The first is the instruction that failed | Return addresses |
| `windows-filter` | From the start of the image | Return addresses |
| `windows-event-log` | From the start of the image. Only one place | |
| `dotnet` | From the start of the image | Return addresses, the first too, unless the processor itself noticed the mistake: `System.NullReferenceException` and `System.DivideByZeroException` |
| `kotlin`, `gdscript` | Names and lines only: a report with `at` is refused | |
| `person` | Nothing. Always with `problem` | |

A return address is the instruction after the call: look up the one before.

## Answers

| Status | The app |
|---|---|
| 2xx | is done |
| 409 with `{"day":"2026-12-29"}`, only to `/count` | resends once for that day, unless it was counted then. After a second 409 it waits as below |
| 400, 413 | deletes the message: it can never be accepted |
| 410 with `{"stop":"count"}` or `{"stop":"report"}` | sends none of that kind for 30 days |
| anything else, or none | keeps it and tries at a later start or return to the front, at least an hour on |

A report is deleted unsent after 30 days, also while a 410 holds it back. For an app, version, `v` or listed value that the server doesn't know, a report gets 503, so that it comes
again once the server does. A count gets 204: it is noted as unknown, and one of an unknown version still counts for the app.
