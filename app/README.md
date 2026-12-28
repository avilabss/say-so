# Say So in an app

One Rust crate, with a small native part per system. For Android 8, iOS 16, macOS 13, Windows 10 (64-bit) and Linux, or newer.

## What the app does

1. **Start it first of all:** what crashes earlier isn't noticed.
2. **`came_to_front`** at the start and whenever the app comes back. It sends what is due, on a thread of its own.
3. **`used("scan")`** when a feature is used, and `finished_a_task` once the person got something done.
4. **Ask to count** when `should_ask_to_count` says so. Closing the question is a no: `set_counts(false)`.
5. **Ask about a crash:** show `crash_to_ask_about`, then `submit_report` or `discard_report`. If `should_ask_first` is true, the last two
   starts failed, so ask before the rest of the app loads.
6. **In the settings:** both choices (`set_counts`, `set_reporting`), what a count says (`example_count`), and "Report a problem"
   (`describe_problem`, show it, `submit_report`). If saving a choice returns false, say so.
7. **Say what became of a report:** `submit_report` tells whether it goes out, couldn't be saved, or was already answered elsewhere.

The wording is in [docs/design.md](../docs/design.md#the-questions). [`example/`](example) does all of this, in a terminal and with the screens of Android, Apple and Windows.

## Linux

```rust
let app = App { server: "https://reports.example.org".into(), name: "example".into(), version: "1.4.0".into(), build: "412".into() };
let say_so = SaySo::start(app, folder, Arc::new(Linux::new()));
```

`folder` is one of the app's own, for its settings and used by nothing else. The panic hook and the signal handlers that were there before still run. A library that
recovers from signals by itself has to be started later, so that it sees them first.

## Android

The app's own Rust library takes the crate along, with UniFFI for the Kotlin side (by `path` until it is on crates.io):

```toml
say-so = { version = "0.1", features = ["uniffi"] }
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
hears of it.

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
`await`. The places are only known in a program built with Native AOT.

An app all in Rust uses `SaySo::start(app, folder, Arc::new(Windows))`.

## Builds

- **`panic = "abort"`** in the release profile. Otherwise a panic that something catches is reported although the app went on.
- **Keep the symbols** of each release: `debug = "line-tables-only"` and no `strip` in Cargo's profile, then keep the file and strip the copy that
  is shipped. Android's Gradle plugin strips by itself. `llvm-symbolizer` finds the lines; GNU's `addr2line` misses them in some builds.
- **Apple:** `DEBUG_INFORMATION_FORMAT = dwarf-with-dsym`, and keep the `.dSYM`. It has the lines of the Rust part too.
- **Windows:** keep the `.pdb` of the program and of the library, and ship neither.
- **An ID in each library:** for Android, `-C link-arg=-Wl,--build-id=sha1`, see [`.cargo/config.toml`](.cargo/config.toml). The others have it already, on Windows with the PDB.
- **R8:** `-keepattributes LineNumberTable,SourceFile`, and keep `mapping.txt` of each release.
- **Announce** the version and its features to the server before the release is out: [deploy/README.md](../deploy/README.md).

## Trying it out

Run the server, announce `example` 1.4.0 with `scan` and `export`, and then either

- on Linux: `SAY_SO_SERVER=http://127.0.0.1:8080 cargo run -p example`, or
- in `example/android`: `./gradlew installRelease`, with `adb reverse tcp:8080 tcp:8080` for a phone that is plugged in, or
- `example/apple/Example.xcodeproj` in Xcode. `SAY_SO_SERVER` in the build settings is the server's address, or
- in `example/windows`: `dotnet publish`, then `Example.exe http://127.0.0.1:8080`.
