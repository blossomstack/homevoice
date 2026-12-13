import AVFoundation
import SwiftUI

struct HomeView: View {
    @Environment(Session.self) private var session
    @State private var status: Status?
    @State private var missed: [Missed] = []
    @State private var sayText = ""
    @State private var error: String?
    @State private var player: AVAudioPlayer?
    @State private var playing: String?
    // Debug screenshots: `-hvVoiceTest <id>` opens that voice test.
    @State private var showTests = UserDefaults.standard.string(forKey: "hvVoiceTest") != nil

    var body: some View {
        NavigationStack {
            List {
                Section("Speakers") {
                    if let speakers = status?.speakers, !speakers.isEmpty {
                        ForEach(speakers) { s in
                            SpeakerRow(speaker: s, setVolume: { v in await setVolume(s.name, v) }, setMuted: { m in await setMuted(s.name, m) })
                        }
                    } else if status != nil {
                        Label("No speaker is connected", systemImage: "wifi.slash").foregroundStyle(.secondary)
                    }
                }
                Section {
                    HStack {
                        TextField("Make Potato say something", text: $sayText)
                            .submitLabel(.send)
                            .onSubmit { Task { await say() } }
                        Button {
                            Task { await say() }
                        } label: {
                            Image(systemName: "speaker.wave.2.fill")
                        }
                        .disabled(sayText.trimmingCharacters(in: .whitespaces).isEmpty)
                    }
                } footer: {
                    Text("Every speaker says it out loud.")
                }
                if let timers = status?.timers, !timers.isEmpty {
                    Section("Timers") {
                        ForEach(timers) { t in
                            HStack {
                                Label(t.label.isEmpty ? "Timer" : t.label, systemImage: "timer")
                                Spacer()
                                Text(Duration.seconds(t.secondsLeft).formatted(.time(pattern: .minuteSecond)))
                                    .monospacedDigit()
                                    .foregroundStyle(.secondary)
                            }
                            .swipeActions {
                                Button("Cancel", role: .destructive) { Task { await cancel(t.label) } }
                            }
                        }
                    }
                }
                Section {
                    if missed.isEmpty {
                        Text("None").foregroundStyle(.secondary)
                    }
                    ForEach(missed) { m in
                        Button {
                            Task { await play(m) }
                        } label: {
                            HStack {
                                Image(systemName: playing == m.file ? "stop.circle.fill" : "play.circle")
                                VStack(alignment: .leading) {
                                    Text(m.at.date, format: .dateTime.weekday().hour().minute())
                                    Text(m.speaker).font(.caption).foregroundStyle(.secondary)
                                }
                            }
                        }
                        .swipeActions {
                            Button("Delete", role: .destructive) { Task { await deleteMissed(m) } }
                        }
                    }
                } header: {
                    Text("Missed wake-ups")
                } footer: {
                    Text("Times Potato woke up but heard no request: a false wake, or a question it missed. Play one to hear which.")
                }
                Section {
                    NavigationLink {
                        VoiceTestsView()
                    } label: {
                        Label("Voice test", systemImage: "waveform.badge.mic")
                    }
                } footer: {
                    Text("Read a few sentences around the room to see how well Potato hears you, and which kind of sound cleanup works best here.")
                }
                ErrorBanner(message: error)
            }
            .navigationTitle("Potato")
            .navigationDestination(isPresented: $showTests) { VoiceTestsView() }
            .refreshable { await load() }
            .task {
                while !Task.isCancelled {
                    await load()
                    try? await Task.sleep(for: .seconds(5))
                }
            }
        }
    }

    private func load() async {
        guard let api = session.api else { return }
        if let s = await attempt(session, $error, { try await api.status() }) { status = s }
        if let m = await attempt(session, $error, { try await api.missed() }) { missed = m }
    }

    private func setVolume(_ speaker: String, _ value: Int) async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.setVolume(speaker, value) }
        await load()
    }

    private func setMuted(_ speaker: String, _ muted: Bool) async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.setMuted(speaker, muted) }
        // The speaker confirms, then the status changes: poll briefly for it.
        for _ in 0..<6 {
            try? await Task.sleep(for: .milliseconds(400))
            await load()
            if status?.speakers.first(where: { $0.name == speaker })?.muted == muted { break }
        }
    }

    private func say() async {
        let text = sayText.trimmingCharacters(in: .whitespaces)
        guard let api = session.api, !text.isEmpty else { return }
        if await attempt(session, $error, { try await api.say("all", text) }) != nil { sayText = "" }
    }

    private func cancel(_ label: String) async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.cancelTimer(label) }
        await load()
    }

    private func play(_ m: Missed) async {
        if playing == m.file {
            player?.stop()
            playing = nil
            return
        }
        guard let api = session.api, let data = await attempt(session, $error, { try await api.missedAudio(m.file) }) else { return }
        do {
            try AVAudioSession.sharedInstance().setCategory(.playback)
            let p = try AVAudioPlayer(data: data)
            p.play()
            player = p
            playing = m.file
            try? await Task.sleep(for: .seconds(p.duration))
            if playing == m.file { playing = nil }
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func deleteMissed(_ m: Missed) async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.deleteMissed(m.file) }
        await load()
    }
}

struct SpeakerRow: View {
    let speaker: Speaker
    let setVolume: (Int) async -> Void
    let setMuted: (Bool) async -> Void
    @State private var level: Double = 0
    @State private var editing = false

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Label(speaker.name, systemImage: "hifispeaker.fill")
                Spacer()
                Button {
                    Task { await setMuted(!speaker.muted) }
                } label: {
                    Image(systemName: speaker.muted ? "mic.slash.fill" : "mic.fill")
                        .foregroundStyle(speaker.muted ? .red : .secondary)
                }
                .buttonStyle(.borderless)
                .accessibilityLabel(speaker.muted ? "Turn microphones on" : "Turn microphones off")
                Text(stateText).font(.caption.weight(.medium)).padding(.horizontal, 8).padding(.vertical, 3)
                    .background(stateColor.opacity(0.15), in: Capsule())
                    .foregroundStyle(stateColor)
            }
            HStack {
                Image(systemName: "speaker.fill").foregroundStyle(.secondary)
                Slider(value: $level, in: 0...10, step: 1) { e in
                    editing = e
                    if !e { Task { await setVolume(Int((level * 31 / 10).rounded())) } }
                }
                Image(systemName: "speaker.wave.3.fill").foregroundStyle(.secondary)
            }
        }
        .padding(.vertical, 4)
        .onAppear { level = Double(speaker.volume) * 10 / 31 }
        .onChange(of: speaker.volume) { _, v in if !editing { level = (Double(v) * 10 / 31).rounded() } }
    }

    private var stateText: String {
        if speaker.muted { return "Mic off" }
        return switch speaker.state {
        case "listening": "Listening"
        case "replying": "Talking"
        default: "Ready"
        }
    }

    private var stateColor: Color {
        if speaker.muted { return .red }
        return switch speaker.state {
        case "listening": .blue
        case "replying": .green
        default: .secondary
        }
    }
}
