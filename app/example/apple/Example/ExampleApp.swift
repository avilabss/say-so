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
    @State private var question: Question?
    @State private var problem = ""
    @State private var told: String?
    /// Of the report that was just sent, to copy it
    @State private var number: String?
    /// To tell once the question is gone, as only one of the two can show
    @State private var tellNext: String?
    @State private var elsewhere = false
    @AppStorage("crashes at every start") private var crashesAtStart = false

    var body: some View {
        Form {
            if asksToCount { countQuestion }
            app
            settings
            crashes
        }
        .formStyle(.grouped)
        .task {
            let started = await ExampleApp.starting.value
            // Before anything else of the app loads, in case it is that which crashes
            let asksFirst = await Task.detached { started.shouldAskFirst() }.value
            if !asksFirst && crashesAtStart { crash(how: "panic") }
            saySo = started
            started.cameToFront()
            await look()
        }
        .onReceive(NotificationCenter.default.publisher(for: .saySoCrash)) { _ in Task { await look() } }
        #if os(macOS)
        // The phase stays the same when somebody goes to another app and comes back
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in saySo?.cameToFront() }
        #else
        .onChange(of: phase) { phase in if phase == .active { saySo?.cameToFront() } }
        #endif
        .sheet(item: $question, onDismiss: { told = tellNext; tellNext = nil }) { question in
            ReportQuestion(question: question) { answer($0, note: $1) }
        }
        .alert(told ?? "", isPresented: Binding { told != nil } set: { _ in told = nil; number = nil }) {
            // The alert breaks the number over two lines, with a hyphen that isn't part of it
            if let number { Button("Copy the number") { copy(number) } }
            Button("OK", role: .cancel) {}
        }
    }

    /// Whether there is something to ask. Reads files, so not on the main thread.
    private func look() async {
        guard let saySo else { return }
        asksToCount = saySo.shouldAskToCount()
        let found = await Task.detached { saySo.crashToAskAbout() }.value
        if question == nil, let found { question = Question(report: found, isCrash: true) }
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
                question = Question(report: report, isCrash: false)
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
            Toggle("At every start", isOn: $crashesAtStart)
        }
    }

    private func stop(_ how: @escaping @Sendable () -> Void) {
        if elsewhere { Thread.detachNewThread(how) } else { how() }
    }

    /// False if that couldn't be saved. Then the question stays, for another try.
    private func answer(_ answer: ReportQuestion.Answer, note: String) -> Bool {
        guard let saySo, let id = question?.report.id else { return true }
        if answer == .no {
            saySo.discardReport(id: id)
            question = nil
            return true
        }
        let submitted = saySo.submitReport(id: id, note: note)
        if submitted == .notSaved { return false }
        question = nil
        // Without "Always" too, as the person may have said no in the other window
        if submitted == .gone {
            tellNext = "Not sent, as this was already answered in another window."
            return true
        }
        number = id
        let isKept = answer == .yes || saySo.setReporting(reporting: .always)
        tellNext = "Thanks, it's on its way. To have it deleted, write to privacy@example.org and name this number:\n\(id)" + (isKept ? "" : "\n\(Self.lost)")
        return true
    }

    private func copy(_ text: String) {
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        #else
        UIPasteboard.general.string = text
        #endif
    }

    private static let lost = "Your choice couldn't be saved. Is the storage full?"

    private func tellIfLost(_ isKept: Bool?) {
        if isKept == false { told = Self.lost }
    }
}

struct Question: Identifiable {
    let report: SaySoReport
    /// Or else a problem that the person has just described
    let isCrash: Bool
    var id: String { report.id }
}

/// Shows all that would be sent. A new one for each report, so that a note never ends up with another.
struct ReportQuestion: View {
    enum Answer { case yes, always, no }

    let question: Question
    let onAnswer: (Answer, String) -> Bool
    @State private var note = ""
    @State private var isLost = false

    var body: some View {
        VStack {
            Text(question.isCrash ? "The app stopped unexpectedly last time" : "This would be sent").font(.headline)
            if question.isCrash { TextField("Add a sentence, if you like", text: $note) }
            ScrollView {
                Text(question.report.text).font(.caption.monospaced()).frame(maxWidth: .infinity, alignment: .leading)
            }
            if isLost { Text("That couldn't be saved. Is the storage full?") }
            Button("Send") { isLost = !onAnswer(.yes, note) }
            if question.isCrash { Button("Always send") { isLost = !onAnswer(.always, note) } }
            Button("Don't send", role: .cancel) { isLost = !onAnswer(.no, "") }
        }
        .padding()
        .frame(minHeight: 400)
        .interactiveDismissDisabled()
    }
}

@inline(never)
private func readsBehindTheEnd(_ numbers: [Int]) -> Int { numbers[3] }
