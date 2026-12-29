import Foundation
import MetricKit

extension Notification.Name {
    /// A crash of an earlier start has just become known. Comes on any thread, mostly right after the start
    static let saySoCrash = Notification.Name("say-so-crash")
}

/// Call it first of all, and once. The version is the one in the app's Info.plist.
func startSaySo(server: String, name: String) -> SaySo {
    // On a Mac, all apps without a sandbox share the first folder
    let own = URL.applicationSupportDirectory.appending(path: Bundle.main.bundleIdentifier ?? name)
    return startSaySo(server: server, name: name, folder: own.appending(path: "say-so"))
}

/// With another folder of the app, for this alone. For test builds with the same bundle ID, or a yes given in them counts for the
/// real one too. MetricKit doesn't say which of the two crashed, so only another bundle ID keeps their crashes apart.
func startSaySo(server: String, name: String, folder: URL) -> SaySo {
    let info = Bundle.main.infoDictionary ?? [:]
    let app = SaySoApp(
        server: server, name: name, version: info["CFBundleShortVersionString"] as? String ?? "",
        build: info["CFBundleVersion"] as? String ?? "")
    let saySo = SaySo.start(app: app, folder: folder.path(percentEncoded: false), platform: ApplePlatform())
    let records = Records(saySo: saySo)
    Records.kept = records
    MXMetricManager.shared.add(records)
    return saySo
}

/// Called from Rust, on its own thread.
private final class ApplePlatform: Platform {
    func device() -> SaySoDevice {
        let version = ProcessInfo.processInfo.operatingSystemVersion
        #if os(macOS)
            let (system, model) = ("macos", text(of: "hw.model"))
        #else
            let model = text(of: "hw.machine")
            let system = model.hasPrefix("iPad") ? "ipados" : "ios"
        #endif
        return SaySoDevice(
            system: system, version: "\(version.majorVersion).\(version.minorVersion).\(version.patchVersion)",
            mainVersion: UInt8(exactly: version.majorVersion), model: model, notesNativeCrashes: true)
    }

    private func text(of name: String) -> String {
        var size = 0
        sysctlbyname(name, nil, &size, nil, 0)
        var bytes = [UInt8](repeating: 0, count: size)
        sysctlbyname(name, &bytes, &size, nil, 0)
        return String(decoding: bytes.prefix { $0 != 0 }, as: UTF8.self)
    }

    func post(url: String, body: Data) -> Posted {
        guard let url = URL(string: url) else { return .notSent }
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.httpBody = body
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        // Apple's own ones name the app, the system's version and the person's languages
        request.setValue("say-so", forHTTPHeaderField: "User-Agent")
        request.setValue("", forHTTPHeaderField: "Accept-Language")

        // Without what the app or the person keeps: cookies, answers, passwords. Seconds, long enough for a bad mobile connection
        let settings = URLSessionConfiguration.ephemeral
        settings.httpCookieStorage = nil
        settings.urlCache = nil
        settings.urlCredentialStorage = nil
        settings.timeoutIntervalForRequest = 15
        settings.timeoutIntervalForResource = 60
        let session = URLSession(configuration: settings, delegate: NoRedirects(), delegateQueue: nil)
        defer { session.invalidateAndCancel() }

        var posted = Posted.noAnswer
        let done = DispatchSemaphore(value: 0)
        session.dataTask(with: request) { answer, response, error in
            if let response = response as? HTTPURLResponse {
                posted = .answered(status: UInt16(response.statusCode), body: answer ?? Data())
            } else if let error = error as? URLError, neverConnected.contains(error.code) {
                posted = .notSent
            }
            done.signal()
        }.resume()
        done.wait()
        return posted
    }

    /// MetricKit can't be asked, see `Records`.
    func crashes(after: Int64) -> [SystemCrash] { [] }
}

private let neverConnected: Set<URLError.Code> = [
    .appTransportSecurityRequiresSecureConnection, .callIsActive, .cannotConnectToHost, .cannotFindHost, .dataNotAllowed,
    .dnsLookupFailed, .internationalRoamingOff, .notConnectedToInternet, .secureConnectionFailed, .serverCertificateHasBadDate,
    .serverCertificateHasUnknownRoot, .serverCertificateNotYetValid, .serverCertificateUntrusted,
]

private final class NoRedirects: NSObject, URLSessionTaskDelegate {
    func urlSession(
        _: URLSession, task _: URLSessionTask, willPerformHTTPRedirection _: HTTPURLResponse, newRequest _: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }
}

/// Apple's records of crashes and hangs
private final class Records: NSObject, MXMetricManagerSubscriber {
    /// MetricKit doesn't keep it
    nonisolated(unsafe) static var kept: Records?
    private let saySo: SaySo

    init(saySo: SaySo) { self.saySo = saySo }

    func didReceive(_ payloads: [MXDiagnosticPayload]) {
        let crashes = payloads.flatMap { payload in payload.crashDiagnostics?.map { _ in payload.timeStampEnd } ?? [] }
        for payload in payloads {
            // Two seconds, as the record is made a moment after the crash
            let isAlone = crashes.filter { abs($0.timeIntervalSince(payload.timeStampEnd)) <= 2 }.count == 1
            for crash in payload.crashDiagnostics ?? [] {
                let signal = crash.signal?.intValue ?? 0
                report(crash, crash.callStackTree, names[signal] ?? "signal-\(signal)", payload.timeStampEnd, isAlone)
            }
            for hang in payload.hangDiagnostics ?? [] { report(hang, hang.callStackTree, "hang", payload.timeStampEnd, false) }
        }
        NotificationCenter.default.post(name: .saySoCrash, object: nil)
    }

    /// As in <signal.h>
    private let names = [
        4: "SIGILL", 5: "SIGTRAP", 6: "SIGABRT", 8: "SIGFPE", 9: "SIGKILL", 10: "SIGBUS", 11: "SIGSEGV", 12: "SIGSYS",
    ]

    private func report(_ record: MXDiagnostic, _ tree: MXCallStackTree, _ what: String, _ at: Date, _ isAlone: Bool) {
        // Such as "iPhone OS 27.2 (24C55)"
        let system = record.metaData.osVersion.split(separator: " ").first { $0.first?.isNumber == true }
        let recorded = Recorded(
            at: Int64(at.timeIntervalSince1970), version: record.applicationVersion,
            build: record.metaData.applicationBuildVersion, systemVersion: String(system ?? ""), what: what,
            stack: stack(in: tree, isHang: what == "hang"))
        isAlone ? saySo.recordedAlone(recorded: recorded) : saySo.recorded(recorded: recorded)
    }

    /// Of the thread that crashed or hung, from where it stopped.
    private func stack(in tree: MXCallStackTree, isHang: Bool) -> [Offset] {
        let stacks = (try? JSONDecoder().decode(Tree.self, from: tree.jsonRepresentation()))?.callStacks ?? []
        var frame = (stacks.first { $0.threadAttributed == true } ?? stacks.first)?.callStackRootFrames?.first
        var stack: [Offset] = []
        while let here = frame {
            // Functions that the compiler put into each other are one place, told once for each
            let place = Offset(file: here.binaryUUID ?? "", at: here.offsetIntoBinaryTextSegment ?? 0)
            if stack.last != place { stack.append(place) }
            // The one that was seen most often, where a hang was looked at more than once
            frame = here.subFrames?.max { ($0.sampleCount ?? 0) < ($1.sampleCount ?? 0) }
        }
        // A crash is told from where it stopped, a hang from where its thread began. 128 places are what a report holds
        return Array((isHang ? stack.reversed() : stack).prefix(128))
    }

    private struct Tree: Decodable {
        struct Stack: Decodable {
            var threadAttributed: Bool?
            var callStackRootFrames: [Frame]?
        }
        struct Frame: Decodable {
            var binaryUUID: String?
            var offsetIntoBinaryTextSegment: UInt64?
            var sampleCount: Int?
            var subFrames: [Frame]?
        }
        var callStacks: [Stack]?
    }
}
