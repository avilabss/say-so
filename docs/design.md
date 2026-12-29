# Say So: design

Say So lets a native app report crashes and count its use, after a yes and without tracking anyone. This is the plan before
the build. Numbers marked **m** were measured in December 2026 with throwaway code on real devices, the rest is cited or
called an estimate.

**In short:** one small Rust crate with a thin native part per system reads the crash record the system already keeps. It
sends short JSON messages of our own to one small server. That server adds up the counts, turns code positions into names,
passes reports to GlitchTip and keeps the GitHub issues current. It adds 74 to 86 KB to an app's download and runs on one
server for €5.99 a month, at 1,000 as at 1,000,000 daily users.

## In the app

The crate (MIT) holds everything that must be the same everywhere: messages, dates, consent, what is kept on the device. Apps
reach it through the UniFFI bindings they already have, a game engine through a plain C interface. The native part per
system is one file that reads the system's crash record and posts the message with the system's own HTTP client.

| Added to an app's core (**m**) | Android arm64, compressed | iPhone, compressed | Windows x64, compressed |
|---|---|---|---|
| **Our crate, system's HTTP client** | **85 KB**, about 18 of them its bindings for Kotlin | **74 KB** | **86 KB** |
| The part of it that catches panics, alone | 18 KB | not needed | 16 KB |
| Our crate, HTTP client in Rust (`ureq`) | 154 KB | | 156 KB |
| Sentry's Rust crate | 520 KB | | 458 KB |

The 85 KB are many small parts (**m**): the bindings about 18, reading and writing JSON about 11, the rest is the rules themselves, what
they need of Rust's standard library, and the tables for walking the stack. Dates and random numbers are under 1 KB. It was 100
before saving the state was made once instead of for every setting, reports were kept as finished text, and two sorts, a map and a
second printer for JSON were gone. Left out as not worth it: stronger optimisation (3 KB) and a JSON reader of our own.

It starts on a thread of its own next to the app, so the first picture of the example app comes about as early as without it:

| First picture (**m**) | Without | On its own thread | On the main thread |
|---|---|---|---|
| Galaxy M30s, Android 11 | 271 ms | 271 ms | 293 ms |
| iPhone 8, iOS 16 | 264 ms | 277 ms | 290 ms |
| iPhone 15, iOS 27 | 231 ms | 232 ms | 231 ms |
| A fast Windows PC | 198 ms | 200 ms | 193 ms |

These are medians of 12 to 14 starts each; single ones on the iPhone 8 differ by 15 ms either way. On Android, 11 ms of the last column
are JNA registering the bindings. Reading Android's records took up to 13 ms and Windows' log 21 ms (**m**), on a thread of its own too.

In C#, `HttpClient` alone adds 3 MB to a program (**m**), so Windows posts through WinHTTP. Linux has no HTTP client that is always there and uses `ureq`. An app in an engine without a Rust core gets a
library of 168 KB (**m**).

### Catching crashes

| Where | How | Position in the code | Shown to work |
|---|---|---|---|
| Android 12 and newer, native and Rust | `ApplicationExitInfo`, the system's record | Module build ID and `rel_pc` | Galaxy S22, Android 16 |
| Android 8 to 11, Rust | Panic hook. Other native faults there are missed | Module and offset from its start | Galaxy M30s, Android 11 |
| Android, Kotlin | Uncaught-exception handler: the system's record has no stack for these | Class, method, line, as R8 named them | Both phones |
| Android 11 and newer, hangs | `ApplicationExitInfo` (ANR), main thread | Class, method, line | Both phones |
| iPhone, iPad, Mac: Swift and Rust | MetricKit, at the next start | Binary UUID and offset from its start | iPhone 8 with iOS 16, iPhone 15, iPad Pro and MacBook Pro with 27 |
| Windows, C# (Native AOT) | `AppDomain.UnhandledException`, WinUI's `UnhandledException`, and the screen thread's `SynchronizationContext` | Address minus image base | A WinUI 3 app on Windows 11 |
| Windows, Rust | Panic hook | Module and offset | The same app |
| Windows, native faults | Exception filter in Rust | Module and offset | The same app, also a full stack. Not on WinUI's own thread, see below |
| Windows, all else | The system's event log | Module and one offset, no stack | The same app |
| Linux, Rust and native | Panic hook and signal handler | Build ID and offset | Yes, also with a full stack and after a call to nowhere |
| GDScript | Godot's `Logger` with [`always_track_call_stacks`](https://docs.godotengine.org/en/4.8/classes/class_logger.html) | Script function and line | From the documentation |

- **The system's record holds too much.** Android's was 280 KB, with the panic text, file paths and 140 open files (**m**). The
  native part copies positions only. Panic and exception messages are never read, because they often contain a file name.
- **MetricKit doesn't need "Share With App Developers".** An iPhone 8 with that switch off still delivered (**m**). On the Mac
  it was on, so there we don't know.
- **MetricKit's gaps (**m**).** The process of iOS 16 that writes crash records learns of a new app only when it starts again, so
  the first crashes after installing can be missed there. It also rounds the time of a crash down to the minute. An overflow of the
  stack comes without a stack from iOS 16. The records leave out the files' names, so the crate looks them up by UUID among the
  files that are loaded at the next start.
- **WinUI ends the app by itself (**m**).** An exception after an `await` on its thread reaches neither .NET's handler nor WinUI's own:
  its message loop [ends the process first](https://github.com/microsoft/microsoft-ui-xaml/issues/5568). The thread's
  `SynchronizationContext` sees it before that. What is put straight into its `DispatcherQueue`, and native faults on that thread, only
  reach Windows' log. That names the instruction for a fault, but only WinUI's own file for an exception.
- **Windows' log has the crashes of all programs and all accounts, and doesn't tell the app's version.** So each start writes down its
  process number, when that was created, and the version. Only a crash of such a process is ours, and only if we haven't noted it
  ourselves. This list stays on the device. For a call to nowhere, the log has the address itself, which is left out.
- **Hangs.** iOS 16 delivered one at once, iOS 27 and macOS nothing within a minute or at the next start (**m**). Windows and Linux record no
  position. There a thread of ours would ask the screen's thread for a sign of life every 5 seconds while the app is in front,
  and note its stack after 5 without an answer. That comes last, once its battery cost is measured.
- **A crash at every start** would never reach the question, nor send anything after "Always". After two in a row within 10 seconds of the start,
  the question comes before anything else loads. What needs no answer is sent then. All of it takes up to 3 seconds. A try that the
  app ended in is repeated at the next start, three times at most, in case it is the sending that crashes. With "Always", the report was there after
  the second or third start on a Galaxy S22, a Galaxy M30s, an iPhone 15, a Mac, Windows and Linux, also with a server that took 2.5 seconds (**m**).
- **Only a known crash counts for that,** not a start that ended soon: people look at something and close the app, or the system ends it in the
  background. Android's and Windows' own records and the crate's notes tell. MetricKit tells too late, so on Apple's systems a signal handler
  leaves an empty file and then lets the crash go on, with the same signal and places in MetricKit as without it (**m**). The handler raises the
  signal again, since a sent one looks like a fault but wouldn't come back by itself. Apple's record stays the same (**m**). After eight short looks
  in a row, `should_ask_first` took under 8 ms on both Galaxys, and on the Mac and the iPhone as long as at the first start (**m**). It waits
  0.1 seconds at most there, however slow the system's records are. Only if the app ended while it read them, the next start gives them the 3 seconds.
- **A crash belongs to a start of the app,** and each start keeps what the person had chosen when it ended. So a crash that only becomes known later
  is asked about, sent or forgotten by the choice of its time, whatever the clock said. Each start has a random number that goes with its notes
  and with Android's record, and stays on the device. Windows' log names the process. MetricKit has only the second, so with
  "Always" a crash is sent without a question only if our signal handler left its mark in that second, and it tells
  of no other crash around then. Any other crash and every hang is asked about. That is each crash on iOS 16, which has only the minute:
  another start may have crashed in it, under another choice.
- **A test build** with the same application ID but its own folder doesn't know the numbers of the other's starts, so each sees only its own crashes.
  With MetricKit there is no way to tell, so there only another bundle ID helps.
- **The crate's notes are read before the system's records,** and stay until their reports are written down. An app that crashes soon again may
  never get to the end of slow records.
- **MetricKit repeats a place** for each function that the compiler put into another. Only one is kept. A function that calls itself is then
  there twice: where it stopped, and where it called itself.

**Symbols.** Each release build keeps its symbols and uploads them to our server: line tables for Rust, dSYM, PDB, the R8 mapping
file, and later the list of scripts. The shipped files don't grow (**m**). Rust libraries for Android need
`-C link-arg=-Wl,--build-id=sha1`, otherwise they carry no ID to match (**m**). Godot offers symbols for its
[official Android templates](https://docs.godotengine.org/en/stable/tutorials/platform/android/resolving_crashes_on_android.html);
for other systems the engine has to be built with them.

## The messages

JSON, because the person is shown exactly what is sent. A new connection costs 6.7 KB (**m**) and a message about 200 bytes, so a
denser format would save nothing.

[`messages.md`](messages.md) has every field and rule, and `messages/` the samples that app and server are both tested against. The two most
usual ones:

```json
{"v":1, "app":"example", "version":"1.4.0", "system":"android", "system_version":"16",
 "day":"2026-12-28", "first":["week"], "used":{"scan":"6-20","export":"1"}}
```
```json
{"v":1, "id":"5f0c…32 hex digits", "app":"example", "version":"1.4.0", "build":"412", "system":"android",
 "system_version":"16", "device":"SM-S908B", "arch":"aarch64", "lib":"0.1.0", "source":"android-exit-info",
 "kind":"fault", "day":"2026-12-27", "times":1, "modules":[{"id":"d29b04b8…","name":"libcore.so"}],
 "errors":[{"type":"SIGSEGV","stack":[{"module":0,"at":130764},{"name":"a.b.c","line":12}]}], "note":"I pressed scan twice"}
```

- **`id`** recognises a resend, and lets a person ask for deletion. It is new for each report, so two reports never show that they
  belong together.
- **`source`** says who recorded the crash, and `at` is that source's number unchanged. The server knows what each source means, so a
  mistake in reading it is put right there and not in installed apps.
- **The device keeps** at most 3 different reports, for 30 days. The same crash again only raises `times`, until the first try to send it.
  "Always" covers what happens after that choice. What was waiting before is still asked about.
- **410** stops an app from sending for 30 days, should a version ever send too much.

## Counting

The server accepts only its own current day. Otherwise it answers 409 with that day; the app works the flags out again and
resends once. The app keeps the last day the *server* counted it, and compares weeks and months with that.

| Case | What happens |
|---|---|
| Wrong clock, midnight | Put right by the 409. The app tries once per day of the device's clock, so one that is hours off can miss a day |
| Offline days | Not sent later. The next message carries the right flags, so week and month stay right if the person is online once in each |
| Time zones | One UTC day for everyone. Someone's evening can count for the next day |
| Before a yes | Nothing is counted on the device either |
| Reinstalled, or several devices | Each installation is new. We count installations, not people, and the dashboard says so |
| Moved to a new phone | If a backup brings the app's settings along, it goes on as the same installation |
| Answer lost | Sent again with `again`. The dashboard shows a range, with and without those |
| Left open for days | Checked whenever the app comes to the front |
| Two windows or processes | A file lock around read, send and write |

Not possible: rolling 7 or 30 days, only calendar weeks and months.

## The server

One Rust program (AGPL-3.0) with SQLite, beside GlitchTip with PostgreSQL, behind Caddy. Only `/count` and `/report` are public.
Dashboard, GlitchTip and symbol upload listen on the VPN alone.

- **Sums only.** Each message raises a few counters and is forgotten. The tables grow with versions and systems, not with people:
  145 MB for a month in which 8 apps, 4 versions, 5 systems and 80 feature steps occur in every combination (**m**), so far less in practice.
- **Names before GlitchTip.** Our server looks up the names (`symbolic` and `proguard`, the libraries Sentry uses) and groups by app, kind and the
  first five functions of our own code. Offsets change with every version, names rarely do. A function that calls itself counts once. Code
  from libraries is recognised by where it lay when it was built. GlitchTip gets finished events: it stores, shows and searches them with their
  notes, for 90 days. What people wrote by themselves stays on our dashboard.
- **Only tables are kept of the symbols,** not the uploaded files: 7 MB for a Linux program of 12, 4 for a Windows one of 21 (**m**). They go
  when no report has needed them for half a year. Each app has its own: anyone can send a report that names a file of another app, whose
  issues may not be public.
- **Without symbols** a report waits for a week. Then it goes to GlitchTip as it is, grouped by the files it names, as a crash can be outside of our
  code. It never gets an issue, since its words are the sender's.
- **Dashboard.** A page of this program: users per day, week and month by app, version and system, new and returning, features,
  and room for store installs, downloads and visits. Grafana takes 249 MB of memory (**m**) for the same charts.
- **Addresses.** Caddy keeps no access log, and its error log has to be switched off for addresses. GlitchTip sees only our server and
  stored no address (**m**). Limits per network live in memory, under a key that changes at each start.
- **Nonsense.** Names of unknown apps, versions, systems and features are never stored. Nobody can prove that a message came from a real app, so a
  day is marked when one network sent over a fifth of it, or when many messages are repeats or unknown.
- **Known names only.** Each release is announced before it is out, with its version and features. What nobody announced is counted under
  "other", and its reports wait in the app.
- **Backup.** Every night a copy of both databases and the symbols, encrypted for a key that isn't on the server, and fetched by a machine of yours
  over the VPN. A restore into an empty setup brought back everything (**m**). A report that was deleted, by request or after 90 days, stays in
  the copies made before: a week on the server, and on the other machine for as long as whoever runs it chooses.
- **Deleting on request.** By the number that the app showed, here and in GlitchTip. GlitchTip only offers to delete a whole problem, so this
  goes through its database. A deleted number is remembered for 31 days, as an app that didn't hear from the server sends its report again,
  and each nightly backup deletes what reached GlitchTip late.
- **When something is down.** Our server: apps keep reports, and that day's count is lost. GlitchTip: reports wait in our database.
  GitHub: the next round catches up.

### GitHub

A GitHub App with one right, issues, on chosen repositories. It has its own name and tokens that last an hour. Every few minutes the
server compares its problems with the issues and corrects the difference, so a missed round does no harm.

- **An issue holds** the function names and lines, kind, app versions, systems, counts and "1 report has a note". Never the device
  model, a report's `id` or anything not found in our own symbol files. A sender can so choose among our words but not write any.
- **At most 10 new issues a day per product,** since anyone can invent reports, and invented positions do point at real functions. Up to 5 of them
  are about what people wrote. Those are opened first when the day begins, so a flood of either kind leaves room for the other. The rest wait on
  the dashboard. Counts are updated at most once an hour; GitHub allows
  [500 changes an hour](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api).
- **Reopening.** Only a report from a version that was announced after the issue was closed reopens it. GlitchTip's own rule can't be used: it
  reopened a problem when an *older* version reported it (**m**). An issue closed as not planned or as a duplicate stays closed, and a
  deleted one isn't opened again.
- **"Report a problem"** opens an issue too, one for each report, in the same repository. That may be public, and the app promises that only we
  read what someone writes. So the issue says only that somebody reported a problem, the version, the system and the day it came in. The
  dashboard finds the text by the issue's number. The issue doesn't have the version of the system, which is the sender's text, nor the
  `id`, with which the report can be deleted. It is opened once that day is over in UTC, as GitHub shows the minute of opening.
- **The words can't be in an issue,** not even in a private one: it keeps every earlier text and
  [an app can't delete one](https://docs.github.com/en/issues/tracking-your-work-with-issues/administering-issues/deleting-an-issue), so they could go neither after 90 days nor
  when someone asks. When the report is deleted, its issue stays, and the dashboard says for its number that the report is gone.
- **The number is GitHub's own,** which nobody can edit and a repository never gives twice. The repository is known by GitHub's ID, as one that
  was deleted and made anew counts from 1 again. A number of ours could be given again after a restored backup, and an old issue would lead
  to what someone else wrote. A random mark, hidden in the issue, tells a restored server which report it is about. If someone copied it
  into a second issue by then, neither leads to a report.

## Stores and law

This is a reading of the sources, not legal advice.

- **Europe.** Sending stored information from a device needs consent (ePrivacy, Article 5(3)), and the data protection board
  [counts software that calls a server](https://www.edpb.europa.eu/system/files/2024-10/edpb_guidelines_202302_technical_scope_art_53_eprivacydirective_v2_en_0.pdf)
  (paragraph 33). France [exempts some audience measurement](https://www.cnil.fr/fr/cookies-solutions-pour-les-outils-de-mesure-daudience),
  and the Council wants [an exemption for all](https://data.consilium.europa.eu/doc/document/ST-14756-2026-INIT/en/pdf), but that isn't
  law. Asking first is right everywhere: two equal answers, counting and reports asked separately, a no as easy to change as a yes.
- **Privacy policy.** Needed by both stores. It names who is responsible, the hosting company, how long reports are kept, and that addresses
  arrive with every connection but aren't stored. Reports are kept for 90 days and then in backups for as long as those are, such as "deleted
  after 90 days, and from backups within two more weeks". It also says that public issues tell that a problem was reported, with the version, the
  system and the day, and that these stay. The host needs a data processing agreement.
- **Apple.** [Product improvement data with a clear opt-in](https://developer.apple.com/app-store/app-privacy-details/) may be left
  off the label. We suggest declaring it anyway: *Product Interaction*, *Crash Data* and *Customer Support* (the note), not linked to the user, not used for tracking.
- **Google.** The [data safety form](https://support.google.com/googleplay/android-developer/answer/10787469) has no such exception: *App
  interactions*, *Crash logs* and *Other user-generated content*, collected, optional, encrypted in transit, not shared.
  It asks whether people can have their data deleted: they can, by the report's number. Deleting everything within 90 days would count
  too, but the backups keep reports for longer.

## The questions

**Counting** appears once, on the resting main screen after the first finished task, at the latest at the second start. At the very first
start nobody knows the app yet. It is a card that blocks nothing; closing it is a no. People who leave before it are never counted.

> **May we count that you use this app?**
> Once a day the app would tell us that it was used, its version, your system, and roughly how often each feature was used.
> No name, no ID, nothing about your files. We only keep totals. You can change this in Settings.
> *See exactly what is sent*
> [ Don't count ]  [ Count ]

**After a crash,** at the next start:

> **The app stopped unexpectedly last time**
> This report says where in our code it happened. It contains nothing about your files or what you entered.
> *(the whole report)*
> Add a sentence, if you like. Only we read it, so please leave out anything private.
> ☐ Always send reports from now on
> [ Don't send ]  [ Send ]

Settings offer *Ask*, *Always* and *Never*. After sending, the report's number is shown, with the address to write to for anyone who wants it
deleted later. "Report a problem" uses the same sheet and adds: "We can't reply, because we don't know who you are."

"Only we read it" is about the words, and holds with public [issues](#github): they never have any of them.

## What it costs

| Daily users | Messages a second, average | Traffic a month | Reports in 90 days | Server a month |
|---|---|---|---|---|
| 1,000 | 0.01 | 0.2 GB | 1.3 MB | €5.99 |
| 100,000 | 1.2 | 22 GB | 130 MB | €5.99 |
| 1,000,000 | 12 | 215 GB of 20 TB | 1.3 GB | €5.99 |

The reports are an estimate: one user in 200 has a crash each day and half of them send it, at 6 KB each with their names (**m**). GlitchTip has a copy of its own, and the server stops taking reports at 2 GB. On two processors the server took 31,000
counts a second and Caddy 10,500 connections, some perhaps resumed (**m**, small lab computers). Memory is about 0.5 GB of 4: GlitchTip 183 MB,
PostgreSQL 200, Caddy 25, ours 2, 26 under that load, 40 while reading symbols of 20 MB and 205 for 120 MB with all debug information (**m**). The price is
[Hetzner's CX23](https://www.hetzner.com/cloud/cost-optimized/) with IPv4, without VAT. It is often sold out, as is its
Arm sibling CAX11 for €6.49 (both were on 28 December 2026), so everything is built and checked for amd64 and arm64.

The server can be shared. Every container has a limit of its own, 1.7 GB together, so nothing here can take the memory of what runs beside it.

## Compared and rejected

| Instead | Why not |
|---|---|
| Sentry's libraries in the app | 520 KB instead of 85, a server name, messages and IDs to switch off, and their format in our apps for years |
| Minidumps | Contain memory, and with it what people typed. 116 KB more on Android |
| Our own crash handler everywhere | Unneeded where the system records crashes itself, and one more thing that can fail in a broken program |
| Letting GlitchTip find the names | It can, but groups by what the app sends, and a sender's own words could reach a public issue |
| Umami and similar | Recognise visitors from address and browser, which is what we promise not to do. Umami takes 105 MB plus its database (**m**) |
| The app sends its last counted day | Simpler, but puts a date from the person's past on the wire |
| A random number per count, against doubles | Exact, but looks like the ID we promise not to have, and nobody outside could check that we forget it |
| One random feature per day instead of all | Harder to recognise anyone by, but at 1,000 users and 8 features only 125 answers each. Adding up at once and coarse steps have to do |
| What a person wrote, in an issue | Couldn't be deleted again, see [GitHub](#github) |
| A personal GitHub token | Would write issues in a person's name, with that person's rights |
| Proof of a genuine app from Apple or Google | Sends data to them, and doesn't exist on Linux or for downloads outside the stores |

## Order of work

1. Sample messages, and the server's counting with the dashboard.
2. The crate, with counting and crashes on Linux and Android, in **the first app: one that already runs on all five systems and has little logic of its own**.
3. The same app on Apple's systems and Windows. Each step ends with a real crash on a real device that arrives readable.
4. Names, GlitchTip and GitHub, tried on a private repository.
5. The other apps, then the game, which needs its own way in for scripts and engine.
6. Hangs on Windows and Linux, if the battery cost allows.

Still to prove along the way: WinUI's exception handler, Godot's logger and what it costs, hangs on iOS 27, and native faults inside a Flatpak.

## The name

On 28 December 2026 `say-so` was free on crates.io, NuGet, npm and PyPI. Maven Central, the Swift Package Index and GitHub's repository
search showed nothing by that name in this field. The GitHub account `Say-so` is taken by someone else and empty, so the repository would live
under an existing account. `sayso`, without the hyphen, is taken on npm and PyPI and is the name of a few dictation apps. No trademark search was done.
