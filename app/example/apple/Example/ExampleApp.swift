import SwiftUI

@main
struct ExampleApp: SwiftUI.App {
    /// Starts on a thread of its own, so that the first picture needn't wait
    static let starting = Task.detached(priority: .userInitiated) {
        startSaySo(server: Bundle.main.object(forInfoDictionaryKey: "SaySoServer") as! String, name: "example")
    }

    init() { _ = Self.starting }

    var body: some Scene {
        WindowGroup { ContentView() }
    }
}

/// Shows when to ask what.
struct ContentView: View {
    @Environment(\.scenePhase) private var phase
    /// Not there yet in the first picture
    @State private var saySo: SaySo?
    @State private var asksToCount = false
    @State private var report: SaySoReport?
    @State private var note = ""
    @State private var problem = ""
    @State private var told: String?
    @State private var elsewhere = false

    var body: some View {
        Form {
            if asksToCount { countQuestion }
            app
            settings
            crashes
        }
        .formStyle(.grouped)
        .task { saySo = await ExampleApp.starting.value; saySo?.cameToFront(); await look() }
        .onReceive(NotificationCenter.default.publisher(for: .saySoCrash)) { _ in Task { await look() } }
        .onChange(of: phase) { phase in if phase == .active { saySo?.cameToFront() } }
        .sheet(item: $report) { report in question(report) }
        .alert(told ?? "", isPresented: Binding { told != nil } set: { _ in told = nil }) {}
    }

    /// Whether there is something to ask. Reads files, so not on the main thread.
    private func look() async {
        guard let saySo else { return }
        asksToCount = saySo.shouldAskToCount()
        let found = await Task.detached { saySo.crashToAskAbout() }.value
        if report == nil { report = found }
    }

    private var countQuestion: some View {
        Section("May we count that you use this app?") {
            Text("Once a day the app would tell us that it was used, its version, your system, and roughly how often each feature was used. No name, no ID, nothing about your files. We only keep totals. You can change this in Settings.")
            Button("Don't count") { tellIfLost(saySo?.setCounts(yes: false)); asksToCount = false }
            Button("Count") { tellIfLost(saySo?.setCounts(yes: true)); asksToCount = false }
        }
    }

    private var app: some View {
        Section("The app") {
            ForEach(["scan", "export"], id: \.self) { feature in
                Button("Use \(feature)") {
                    saySo?.used(feature: feature)
                    saySo?.finishedATask()
                    asksToCount = saySo?.shouldAskToCount() == true
                }
            }
        }
    }

    private var settings: some View {
        Section("Settings") {
            Button("What is counted") { told = saySo?.exampleCount() }
            Button("Counting on or off") {
                let isKept = saySo?.setCounts(yes: saySo?.counts() != true)
                told = "Counting: \(saySo?.counts() == true)"
                tellIfLost(isKept)
            }
            Button("Reports: ask") { tellIfLost(saySo?.setReporting(reporting: .ask)) }
            Button("Reports: always") { tellIfLost(saySo?.setReporting(reporting: .always)) }
            Button("Reports: never") { tellIfLost(saySo?.setReporting(reporting: .never)) }
            TextField("What went wrong? We can't reply, because we don't know who you are", text: $problem)
            Button("Report a problem") {
                guard let report = saySo?.describeProblem(note: problem) else { return }
                saySo?.sendReport(id: report.id, note: nil)
                problem = ""
            }
        }
    }

    private var crashes: some View {
        Section("Crash") {
            Toggle("On a thread of its own", isOn: $elsewhere)
            ForEach(["panic", "fault", "nowhere", "abort", "overflow"], id: \.self) { how in
                Button(how) { stop { crash(how: how) } }
            }
            Button("trap") { stop { print(readsBehindTheEnd([])) } }
            Button("hang") { Thread.sleep(forTimeInterval: 20) }
        }
    }

    private func stop(_ how: @escaping @Sendable () -> Void) {
        if elsewhere { Thread.detachNewThread(how) } else { how() }
    }

    private func question(_ report: SaySoReport) -> some View {
        VStack {
            Text("The app stopped unexpectedly last time").font(.headline)
            TextField("Add a sentence, if you like", text: $note)
            ScrollView { Text(report.text).font(.caption.monospaced()).frame(maxWidth: .infinity, alignment: .leading) }
            Button("Send") { send(report, always: false) }
            Button("Always send") { send(report, always: true) }
            Button("Don't send", role: .cancel) { saySo?.discardReport(id: report.id); self.report = nil }
        }
        .padding()
        .frame(minHeight: 400)
        .interactiveDismissDisabled()
    }

    private func send(_ report: SaySoReport, always: Bool) {
        if always { tellIfLost(saySo?.setReporting(reporting: .always)) }
        saySo?.sendReport(id: report.id, note: note.isEmpty ? nil : note)
        note = ""
        self.report = nil
    }

    private func tellIfLost(_ isKept: Bool?) {
        if isKept == false { told = "That couldn't be saved. Is the storage full?" }
    }
}

extension SaySoReport: Identifiable {}

@inline(never)
private func readsBehindTheEnd(_ numbers: [Int]) -> Int { numbers[3] }
