import AVFoundation
import SwiftUI

/// Friendly names for the ways the server processes a take.
private func variantTitle(_ name: String) -> String {
    switch name {
    case "live": "Now"
    case "mix": "Plain mics"
    case "echo": "Echo cancel only"
    case "beam": "Beamforming"
    case "beam_live": "Beamforming + cleanup"
    default: name
    }
}

private func percent(_ rate: Double) -> String {
    (min(rate, 1)).formatted(.percent.precision(.fractionLength(0)))
}

/// Past voice tests and a way to start one.
struct VoiceTestsView: View {
    @Environment(Session.self) private var session
    @State private var tests: [VoiceTest] = []
    @State private var error: String?
    @State private var opened: VoiceTest?
    @State private var starting = false

    var body: some View {
        List {
            Section {
                Button {
                    Task { await start() }
                } label: {
                    HStack {
                        Label("Start a voice test", systemImage: "waveform.badge.mic")
                        if starting { Spacer(); ProgressView() }
                    }
                }
                .disabled(starting)
            } footer: {
                Text("You read a few sentences at different spots in the room, one with the TV on and one while Potato talks. The speaker records every microphone, and the server checks which way of cleaning up the sound lets Potato understand you best. About five minutes.")
            }
            if !tests.isEmpty {
                Section("Earlier tests") {
                    ForEach(tests) { t in
                        Button {
                            opened = t
                        } label: {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(t.createdMs.dateFromMs, format: .dateTime.month().day().hour().minute())
                                Text(testSummary(t)).font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        .tint(.primary)
                        .swipeActions {
                            Button("Delete", role: .destructive) { Task { await delete(t) } }
                        }
                    }
                }
            }
            ErrorBanner(message: error)
        }
        .navigationTitle("Voice test")
        .navigationDestination(item: $opened) { t in VoiceTestView(test: t) }
        .refreshable { await load() }
        .task { await load() }
    }

    private func testSummary(_ t: VoiceTest) -> String {
        let recorded = "\(t.takes.count) of \(t.lines.count) lines"
        guard let best = t.score?.variants.first else { return "\(recorded) · \(t.speaker)" }
        return "\(recorded) · best: \(variantTitle(best.name)), \(percent(best.errorRate)) errors"
    }

    private func load() async {
        guard let api = session.api else { return }
        if let t = await attempt(session, $error, { try await api.voiceTests() }) { tests = t }
        if let id = UserDefaults.standard.string(forKey: "hvVoiceTest"), opened == nil {
            UserDefaults.standard.removeObject(forKey: "hvVoiceTest")
            opened = tests.first { $0.id == id }
        }
    }

    private func start() async {
        guard let api = session.api else { return }
        starting = true
        defer { starting = false }
        if let t = await attempt(session, $error, { try await api.newVoiceTest() }) {
            await load()
            opened = t
        }
    }

    private func delete(_ t: VoiceTest) async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.deleteVoiceTest(t.id) }
        await load()
    }
}

/// One test: read the lines, then see how each way of processing did.
struct VoiceTestView: View {
    enum Phase: Equatable {
        case idle
        case waiting(until: Date)
        case reading
        case saving
    }

    @Environment(Session.self) private var session
    @State var test: VoiceTest
    @State private var current = 0
    @State private var phase = Phase.idle
    @State private var lastTake: Take?
    @State private var error: String?
    /// The line whose results are open. Debug screenshots: `-hvVoiceTestLine <n>`.
    @State private var detail: Int? = UserDefaults.standard.string(forKey: "hvVoiceTestLine").flatMap(Int.init)

    var body: some View {
        List {
            if let score = test.score {
                ResultsSection(test: test, score: score, detail: $detail)
            } else if test.scoring {
                Section {
                    HStack {
                        ProgressView()
                        Text("Listening to every take five ways… about a minute.").foregroundStyle(.secondary)
                    }
                }
            } else if let message = test.error {
                Section { Label(message, systemImage: "exclamationmark.triangle").foregroundStyle(.red) }
            }
            if test.score == nil && !test.scoring {
                recorder
            }
            Section {
                ForEach(test.lines, id: \.n) { line in
                    Button {
                        if phase == .idle { current = line.n; lastTake = nil }
                    } label: {
                        HStack(alignment: .firstTextBaseline) {
                            Image(systemName: test.takes[line.n] != nil ? "checkmark.circle.fill" : "circle")
                                .foregroundStyle(test.takes[line.n] != nil ? .green : .secondary)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(line.text)
                                Text(line.station).font(.caption).foregroundStyle(.secondary)
                            }
                            Spacer(minLength: 0)
                            if line.n == current && test.score == nil { Image(systemName: "arrow.left").foregroundStyle(.tint) }
                        }
                    }
                    .tint(.primary)
                    .disabled(test.score != nil || phase != .idle)
                }
            } header: {
                Text("Lines")
            } footer: {
                if test.score == nil { Text("Tap a line to record it again.") }
            }
            if test.score != nil {
                Section {
                    Button("Score again") { Task { await score() } }
                } footer: {
                    Text("Scores the same recordings again, for example after the server's processing changed.")
                }
            }
            ErrorBanner(message: error)
        }
        .navigationTitle(test.score == nil ? "Read aloud" : "Results")
        .navigationBarTitleDisplayMode(.inline)
        .navigationDestination(item: $detail) { n in
            if let score = test.score, let line = test.lines.first(where: { $0.n == n }), let take = score.takes.first(where: { $0.n == n }) {
                TakeDetail(test: test, line: line, take: take, order: score.variants.map(\.name))
            }
        }
        .task {
            current = test.lines.first(where: { test.takes[$0.n] == nil })?.n ?? 0
            await poll()
        }
    }

    // Recording

    private var line: TestLine { test.lines[current] }

    @ViewBuilder
    private var recorder: some View {
        Section {
            VStack(alignment: .leading, spacing: 14) {
                Text(line.station.uppercased()).font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                Text(line.hint).font(.callout).foregroundStyle(.secondary)
                Text(line.text)
                    .font(.title2.weight(.semibold))
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.vertical, 6)
                cue
                recordButton
                if let t = lastTake { TakeLevels(take: t) }
            }
            .padding(.vertical, 6)
        } footer: {
            Text("Line \(current + 1) of \(test.lines.count) on \(test.speaker). Potato won't answer while you record.")
        }
        if test.takes.count == test.lines.count || (test.takes.count >= 3 && phase == .idle) {
            Section {
                Button {
                    Task { await score() }
                } label: {
                    Label(test.takes.count == test.lines.count ? "See the results" : "Score the \(test.takes.count) lines so far", systemImage: "chart.bar")
                }
                .disabled(phase != .idle)
            }
        }
    }

    @ViewBuilder
    private var cue: some View {
        switch phase {
        case .waiting(let until):
            TimelineView(.periodic(from: .now, by: 0.1)) { ctx in
                let left = max(0, until.timeIntervalSince(ctx.date))
                Label(line.echo ? "Potato is starting to talk… \(left, format: .number.precision(.fractionLength(1))) s" : "Stay quiet… \(left, format: .number.precision(.fractionLength(1))) s", systemImage: "hourglass")
                    .foregroundStyle(.orange)
            }
        case .reading:
            Label("Read now, then tap Done", systemImage: "mic.fill").foregroundStyle(.green)
        case .saving:
            Label("Saving…", systemImage: "arrow.up.circle").foregroundStyle(.secondary)
        case .idle:
            EmptyView()
        }
    }

    private var recordButton: some View {
        Button {
            Task { phase == .idle ? await record() : await stop() }
        } label: {
            Label(phase == .idle ? (test.takes[current] == nil ? "Record" : "Record again") : "Done", systemImage: phase == .idle ? "record.circle" : "stop.circle.fill")
                .font(.headline)
                .foregroundStyle(.white)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 8)
        }
        .buttonStyle(.borderedProminent)
        .tint(phase == .idle ? .red : .green)
        .disabled(phase == .saving || isWaiting)
    }

    private var isWaiting: Bool {
        if case .waiting = phase { true } else { false }
    }

    private func record() async {
        guard let api = session.api else { return }
        lastTake = nil
        guard await attempt(session, $error, { try await api.startTake(test.id, current) }) != nil else { return }
        let until = Date().addingTimeInterval(line.wait)
        phase = .waiting(until: until)
        try? await Task.sleep(for: .seconds(line.wait))
        if case .waiting = phase { phase = .reading }
    }

    private func stop() async {
        guard let api = session.api else { return }
        phase = .saving
        let take = await attempt(session, $error) { try await api.stopTake(test.id, current) }
        phase = .idle
        guard let take else { return }
        lastTake = take
        if let t = await attempt(session, $error, { try await api.voiceTest(test.id) }) { test = t }
        if let next = test.lines.first(where: { test.takes[$0.n] == nil && $0.n > current }) ?? test.lines.first(where: { test.takes[$0.n] == nil }) {
            if !take.tooQuiet && !take.clipped { current = next.n }
        }
    }

    private func score() async {
        guard let api = session.api else { return }
        guard await attempt(session, $error, { try await api.scoreVoiceTest(test.id) }) != nil else { return }
        await poll(force: true)
    }

    /// Refreshes until scoring is over.
    private func poll(force: Bool = false) async {
        guard let api = session.api else { return }
        var first = true
        while !Task.isCancelled {
            if let t = await attempt(session, $error, { try await api.voiceTest(test.id) }) { test = t }
            if !test.scoring && !(force && first) { break }
            first = false
            try? await Task.sleep(for: .seconds(2))
        }
    }
}

extension Take {
    /// The reading barely stands out from the room.
    var tooQuiet: Bool { speechDb - noiseDb < 6 }
}

/// How loud the room and the reading were, with a hint when something's off.
private struct TakeLevels: View {
    let take: Take

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("Room \(Int(take.noiseDb.rounded())) dB · you \(Int(take.speechDb.rounded())) dB · \(Int((take.speechDb - take.noiseDb).rounded())) dB above the room")
                .font(.caption.monospacedDigit())
                .foregroundStyle(.secondary)
            if take.clipped {
                Text("\(Image(systemName: "exclamationmark.triangle")) Too loud: the mics clipped. Step back a little and record it again.").font(.caption).foregroundStyle(.orange)
            } else if take.tooQuiet {
                Text("\(Image(systemName: "exclamationmark.triangle")) Hard to hear you over the room. Record it again a bit louder, or keep it if this is how you usually talk.").font(.caption).foregroundStyle(.orange)
            } else {
                Text("\(Image(systemName: "checkmark")) Recorded \(take.seconds, format: .number.precision(.fractionLength(1))) s").font(.caption).foregroundStyle(.green)
            }
        }
    }
}

/// Every way of processing, best first, and what each heard line by line.
private struct ResultsSection: View {
    let test: VoiceTest
    let score: TestScore
    @Binding var detail: Int?

    var body: some View {
        Section {
            ForEach(Array(score.variants.enumerated()), id: \.element.id) { i, v in
                VariantRow(variant: v, best: i == 0, worst: score.variants.map(\.errorRate).max() ?? 1)
            }
        } header: {
            Text("Which way Potato understands you best")
        } footer: {
            Text("Errors: words the recognizer got wrong, of all the words read (each Chinese character counts as a word). Wake word: lines starting with 小土豆 that woke Potato.")
        }
        Section("What each one heard") {
            ForEach(score.takes, id: \.n) { take in
                if let line = test.lines.first(where: { $0.n == take.n }) {
                    Button {
                        detail = take.n
                    } label: {
                        HStack {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(line.text).lineLimit(1)
                                Text(line.station).font(.caption).foregroundStyle(.secondary)
                            }
                            Spacer()
                            let errors = take.heard.first(where: { $0.variant == score.variants.first?.name })?.errors ?? 0
                            if errors > 0 { Text("\(errors) wrong").font(.caption).foregroundStyle(.secondary) }
                            Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(.tertiary)
                        }
                    }
                    .tint(.primary)
                }
            }
        }
    }
}

private struct VariantRow: View {
    let variant: VariantScore
    let best: Bool
    let worst: Double
    @State private var expanded = false

    var body: some View {
        DisclosureGroup(isExpanded: $expanded) {
            Text(variant.label).font(.caption).foregroundStyle(.secondary)
            ForEach(variant.stations, id: \.station) { s in
                LabeledContent(s.station, value: percent(s.errorRate)).font(.callout.monospacedDigit())
            }
            if variant.falseWakes > 0 {
                Text("Woke \(variant.falseWakes)× on lines without the wake word").font(.caption).foregroundStyle(.orange)
            }
        } label: {
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Text(variantTitle(variant.name)).font(.headline)
                    if variant.live { Tag(text: "In use", color: .blue) }
                    if best { Tag(text: "Best", color: .green) }
                    Spacer()
                    Text(percent(variant.errorRate)).font(.headline.monospacedDigit())
                }
                GeometryReader { g in
                    Capsule().fill(.quaternary)
                        .overlay(alignment: .leading) {
                            Capsule().fill(best ? Color.green : Color.accentColor)
                                .frame(width: max(4, g.size.width * min(1, variant.errorRate / max(worst, 0.01))))
                        }
                }
                .frame(height: 6)
                if variant.wakeLines > 0 {
                    Text("Wake word \(variant.woke) of \(variant.wakeLines)").font(.caption).foregroundStyle(.secondary)
                }
            }
            .padding(.vertical, 4)
        }
    }
}

private struct Tag: View {
    let text: String
    let color: Color
    var body: some View {
        Text(text).font(.caption2.weight(.semibold)).padding(.horizontal, 6).padding(.vertical, 2)
            .background(color.opacity(0.15), in: Capsule()).foregroundStyle(color)
    }
}

/// One line: what was read, what each way heard, and the audio to compare by ear.
private struct TakeDetail: View {
    @Environment(Session.self) private var session
    let test: VoiceTest
    let line: TestLine
    let take: TakeScore
    let order: [String]
    @State private var player: AVAudioPlayer?
    @State private var playing: String?
    @State private var loading: String?
    @State private var error: String?

    var body: some View {
        List {
            Section("Read") {
                Text(line.text).font(.title3)
                if let t = test.takes[line.n] { TakeLevels(take: t) }
            }
            Section {
                ForEach(order, id: \.self) { name in
                    if let h = take.heard.first(where: { $0.variant == name }) {
                        Button {
                            Task { await play(name) }
                        } label: {
                            HStack(alignment: .top, spacing: 10) {
                                Image(systemName: playing == name ? "stop.circle.fill" : "play.circle")
                                    .font(.title3)
                                    .foregroundStyle(.tint)
                                VStack(alignment: .leading, spacing: 3) {
                                    HStack {
                                        Text(variantTitle(name)).font(.subheadline.weight(.semibold))
                                        if h.woke { Image(systemName: "bell.fill").font(.caption).foregroundStyle(.orange) }
                                        Spacer()
                                        Text(h.errors == 0 ? "perfect" : "\(h.errors) wrong").font(.caption.monospacedDigit())
                                            .foregroundStyle(h.errors == 0 ? .green : .secondary)
                                    }
                                    Text(h.text.isEmpty ? "(nothing)" : h.text).font(.callout).foregroundStyle(h.text.isEmpty ? .secondary : .primary)
                                }
                                if loading == name { ProgressView() }
                            }
                        }
                        .tint(.primary)
                    }
                }
            } header: {
                Text("Heard")
            } footer: {
                Text("Tap to hear the recording the way each one processed it. A bell means the wake word fired.")
            }
            ErrorBanner(message: error)
        }
        .navigationTitle(line.station)
        .navigationBarTitleDisplayMode(.inline)
        .onDisappear { player?.stop() }
    }

    private func play(_ variant: String) async {
        if playing == variant {
            player?.stop()
            playing = nil
            return
        }
        guard let api = session.api else { return }
        loading = variant
        let data = await attempt(session, $error) { try await api.takeAudio(test.id, line.n, variant: variant) }
        loading = nil
        guard let data else { return }
        do {
            try AVAudioSession.sharedInstance().setCategory(.playback)
            let p = try AVAudioPlayer(data: data)
            p.play()
            player = p
            playing = variant
            try? await Task.sleep(for: .seconds(p.duration))
            if playing == variant { playing = nil }
        } catch {
            self.error = error.localizedDescription
        }
    }
}

extension Int64 {
    var dateFromMs: Date { Date(timeIntervalSince1970: TimeInterval(self) / 1000) }
}
