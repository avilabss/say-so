# Say So in an app

One Rust crate, with a small native part per system. For Android 8, iOS 16, macOS 13, Windows 10 (64-bit) and Linux, or newer.

## What the app does

1. **Start it first of all:** what crashes earlier isn't noticed.
2. **`came_to_front`** at the start and whenever the app comes back. It sends what is due, on a thread of its own.
3. **`used("scan")`** when a feature is used, and `finished_a_task` once the person got something done. The names are sent, so take
   them from a short list in the code, never from what a person typed, a file's name or an account.
4. **Ask to count** when `should_ask_to_count` says so. Closing the question is a no: `set_counts(false)`.
5. **Ask about a crash:** show `crash_to_ask_about`, then `submit_report` or `discard_report`. Look for one after "Always" too: that is a yes
   from then on, and a crash from before still needs an answer.
6. **Call `should_ask_first` before anything else loads,** and not on the thread for the screen. After two starts in a row that crashed within
   10 seconds, it is true if there is something to ask: then ask at once, or the person never gets to answer. If nothing needs an answer, it
   sends what waits, as the app may be about to crash again. That takes up to 3 seconds in all. After short looks it takes a few milliseconds.
   So the first picture can wait for it, but give up after 0.1 seconds and take the answer when it comes. If there is something to ask, load
   the rest once that is answered.
7. **In the settings:** both choices (`set_counts`, `set_reporting`), what a count says (`example_count`), and "Report a problem"
   (`describe_problem`, show it, `submit_report`). If saving a choice returns false, say so. Don't promise that "Always" never asks: on Apple's
   systems some crashes and all hangs still need an answer, and on iOS 16 each crash.

   Save each choice, also one that looks like no change: while the file can't be read, `reporting` says "Ask" and `counts` says nothing, whatever
   was chosen before. So compare neither with these two nor with the screen, which may show just that. If a control also tells of a change when
   it is only shown, ignore that event by where it comes from. If it says nothing when the shown choice is chosen again, use a button for each
   choice, as the examples do. After a save that worked, leave the screen as it is instead of reading again.
8. **Say what became of a report:** `submit_report` tells whether it goes out, couldn't be saved, or needs no answer any more. If it couldn't
   be saved, leave the question open. Save "Always" only if the report was `Accepted`: if it is `Gone`, the person may have said no in another window.
9. **Show the report's number with an address of yours,** such as "To have it deleted, write to privacy@example.org and name this number". Say So
   doesn't know who runs the server, so the address has to come from you. Reports say nothing about who sent them, so the number is the only way
   to find one, and it isn't shown again. What goes out by itself after "Always" shows none. If a button opens a mail, put the number into the
   `mailto:` link itself: some mail apps on Android ignore an intent's extras. A button that copies the number helps too: Apple's systems
   and GTK may break it, or the address, over two lines with a hyphen that isn't part of it. In SwiftUI's `Text`, an `AttributedString` with the
   `languageIdentifier` "zxx" (no language, so no rules for hyphens) for that part prevents it; in an alert that wasn't tried. In GTK, Pango's
   `insert_hyphens` set to false does.
   [Deleting it](../deploy/README.md#when-someone-wants-their-report-deleted) is one command.
10. **Show how much room a note has:** `note_room`. What is over 4,000 bytes is cut off.

The wording is in [docs/design.md](../docs/design.md#the-questions). [`example/`](example) does all of this, in a terminal and with the screens of Android, Apple and Windows.

## Linux

```rust
let app = App { server: "https://reports.example.org".into(), name: "example".into(), version: "1.4.0".into(), build: "412".into() };
let say_so = SaySo::start(app, folder, Arc::new(Linux::new()));
```

`folder` is one of the app's own, for its settings and used by nothing else. The panic hook and the signal handlers that were there before still run. A library that
recovers from signals by itself has to be started later, so that it sees them first.

GTK ends an app that has no window. So call `hold` before `should_ask_first` begins on another thread, and keep the guard that it returns until the
first window is there: the hold ends when the guard is dropped. Ignore a second activation until then.

## Android

The app's own Rust library takes the crate along, with UniFFI for the Kotlin side. It isn't on crates.io, so name the commit you want, by its
whole number:

```toml
say-so = { git = "https://github.com/avilabss/say-so", rev = "4c1aae10b1f73284684d7329a91250f32564be5f", features = ["uniffi"] }
```
```rust
say_so::uniffi_reexport_scaffolding!();
```

Add [`android/`](android) to the app's Kotlin sources, and call it in `Application.onCreate`, on a thread of its own:

```kotlin
private val starting = FutureTask { startSaySo(this, server = "https://reports.example.org", name = "example") }
val saySo get() = starting.get()

override fun onCreate() {
    super.onCreate()
    Thread(starting).start()
}
```

Call `cameToFront` on a thread too, and look for questions only after the first picture, as [the example](example/android) does. Then the first
picture comes as early as without Say So. On the main thread it comes 22 ms later on a slow phone, mostly because of loading UniFFI's bindings.

A server without HTTPS, for tests, needs `usesCleartextTraffic` in the manifest. That does nothing if any library brings a network security
config, and then nothing arrives, without an error. Put a config of the app's own into `src/debug`, with
`<base-config cleartextTrafficPermitted="true" />`.

After a crash, Android 11 keeps the process until its dialog is closed. A test has to close that before the next start, or it finds the old process.

It uses `setProcessStateSummary`, so nothing else in the app can. In an app that sets a default `java.net.CookieHandler`,
nothing is ever sent, as Android would add the app's cookies.

## iPhone, iPad and Mac

Take the crate along as for Android, and add [`apple/SaySoApple.swift`](apple/SaySoApple.swift) and UniFFI's Swift files to the app. They
use a few names of the app's module, all in [`uniffi.toml`](uniffi.toml). Start it off the main thread:

```swift
static let starting = Task.detached(priority: .userInitiated) {
    startSaySo(server: "https://reports.example.org", name: "example")
}
```

MetricKit tells of a crash whenever it likes, mostly within 0.1 s. So look for `crashToAskAbout` after the first picture and again at each
`Notification.Name.saySoCrash`, as [the example](example/apple) does. In a run from Xcode, the debugger takes the crash and MetricKit never
hears of it. If the main thread is busy at the start, a detached task can wait behind it: `shouldAskFirst` comes sooner on a `DispatchQueue`.

On the Mac, the scene's phase doesn't tell that somebody came back from another app. `NSApplication.didBecomeActiveNotification` does.
A SwiftUI window for "Report a problem" may come back at the next start without the main one. An `NSWindow` with `isRestorable = false` doesn't.

A signal handler notes only that the app crashed. The handlers that were there before still run, and a library that recovers from
signals by itself has to be started later.

Builds with the same bundle ID share the folder, and so the answers. Give test builds one of their own with `folder:`, or a yes given
there counts for the real one too. The same goes for Android and its application ID. On Android each folder also has its own crashes.
MetricKit doesn't tell whose a crash was, so on Apple's systems either build may ask about the other's. Only a bundle ID of its own prevents that.

To see what Say So adds to the app's size, measure an archive. Any other release build still has its table of symbols.

The App Store wants a privacy manifest. [The example's](example/apple/Example/PrivacyInfo.xcprivacy) has all that Say So needs.

## Windows

For C#, add [`windows/SaySoWindows.cs`](windows/SaySoWindows.cs) and the files that
[`uniffi-bindgen-cs`](https://github.com/NordSecurity/uniffi-bindgen-cs) makes. In the constructor of a WinUI app:

```csharp
starting = Task.Run(() => SaySoWindows.Start("https://reports.example.org", "example", "1.4.0", "412", folder));
SaySoWindows.WatchThisThread();
UnhandledException += (_, e) => SaySoWindows.Threw(e.Exception);
```

WinUI ends the app without telling anyone when something throws after an `await` on its thread, or in what the app puts into its
`DispatcherQueue`. `WatchThisThread` sees the first. For the second there is only the log of Windows, which doesn't say where, so rather
`await`. For work from other threads, keep the `SynchronizationContext.Current` that this thread has after `WatchThisThread`, and `Post` to that.
The places are only known in a program built with Native AOT.

Only one `ContentDialog` can be open, so let questions wait for each other. Give the one with a report no default button, or pressing Enter twice
sends it unseen. The scroll bar lies on top of what a dialog shows, so leave room at the right. It was 12 pixels wide where we measured it.

An app all in Rust uses `SaySo::start(app, folder, Arc::new(Windows))`.

## Builds

- **`panic = "abort"`** in the release profile. Otherwise a panic that something catches is reported although the app went on.
- **Keep the symbols** of each release: `debug = "line-tables-only"` and no `strip` in Cargo's profile, then keep the file and strip the copy that
  is shipped. Android's Gradle plugin strips by itself. `llvm-symbolizer` finds the lines; GNU's `addr2line` misses them in some builds.
- **Apple:** `DEBUG_INFORMATION_FORMAT = dwarf-with-dsym`, and keep the `.dSYM`. It has the lines of the Rust part too.
- **Windows:** keep the `.pdb` of the program and of the library, and ship neither.
- **An ID in each library:** for Android, `-C link-arg=-Wl,--build-id=sha1`, see [`.cargo/config.toml`](.cargo/config.toml). The others have it already, on Windows with the PDB.
- **R8:** `-keepattributes LineNumberTable,SourceFile`, and keep `mapping.txt` of each release.
- **Upload** the symbols and then announce the version with its features, before the release is out: [deploy/README.md](../deploy/README.md#with-each-release-of-an-app).

## Trying it out

Run the server, announce `example` 1.4.0 with `scan` and `export`, and then either

- on Linux: `SAY_SO_SERVER=http://127.0.0.1:8080 cargo run -p example`, or
- in `example/android`: `./gradlew installRelease`, with `adb reverse tcp:8080 tcp:8080` for a phone that is plugged in, or
- `example/apple/Example.xcodeproj` in Xcode. `SAY_SO_SERVER` in the build settings is the server's address, or
- in `example/windows`: `dotnet publish`, then `Example.exe http://127.0.0.1:8080`.

In tests of an app of your own:

- **Let the app run for 12 seconds** before a crash that isn't meant to be one at the start. Two in a row within 10 seconds bring `should_ask_first`.
- **Crash it for real,** or with `kill -ABRT`. On Linux, with Rust's usual signal handlers, the first `kill -SEGV` or `kill -BUS` from outside can
  leave the app running, also without Say So. Say So may have noted a crash by then, and notes only the first of each run.
- **Test "Always" first.** What goes out by itself waits until an hour after the last try, also after a report that the person sent themselves.
  Those go out at once.
- **Test "Never" last on Apple's systems.** While any of the last 32 starts had it, a crash that can't be told apart from others is dropped.
  On iOS 16 that is every crash.
- **On iOS 16, use a bundle ID that the phone has known for a while,** such as since the day before. The first crashes of a newly installed
  app can be missing.
