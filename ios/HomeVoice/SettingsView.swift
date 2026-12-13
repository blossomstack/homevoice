import SwiftUI

struct SettingsView: View {
    @Environment(Session.self) private var session
    @State private var settings: Settings?
    @State private var saved: Settings?
    @State private var devices: [Device] = []
    @State private var me: Device?
    @State private var error: String?
    @State private var confirmUnpair = false

    private static let models: [(String, String)] = [
        ("claude-haiku-5-5", "Haiku: fastest"),
        ("claude-sonnet-5-5", "Sonnet: balanced"),
        ("claude-opus-5-5", "Opus: smartest, slowest"),
    ]

    var body: some View {
        NavigationStack {
            Form {
                if let binding = Binding($settings) {
                    Section("Voice") {
                        VStack(alignment: .leading) {
                            Text("Speaking speed: \(binding.wrappedValue.speakingSpeed, format: .number.precision(.fractionLength(2)))×")
                            Slider(value: binding.speakingSpeed, in: 0.6...1.2, step: 0.05)
                        }
                        VStack(alignment: .leading) {
                            Text("Starting volume: \(Int((Double(binding.wrappedValue.defaultVolume) * 10 / 31).rounded())) of 10")
                            Slider(value: Binding(get: { Double(binding.wrappedValue.defaultVolume) }, set: { binding.wrappedValue.defaultVolume = Int($0) }), in: 0...31, step: 1)
                        }
                    }
                    Section {
                        VStack(alignment: .leading) {
                            Text("Wake word sensitivity: \(sensitivityText(binding.wrappedValue.wakeThreshold))")
                            // Higher sensitivity = a lower trigger threshold (the keyword spotter's 0.05-0.5).
                            Slider(value: Binding(get: { 0.55 - binding.wrappedValue.wakeThreshold }, set: { binding.wrappedValue.wakeThreshold = 0.55 - $0 }), in: 0.05...0.5, step: 0.05)
                        }
                    } footer: {
                        Text("More sensitive hears \"小土豆\" from further away but wakes by mistake more often.")
                    }
                    Section {
                        Toggle("Keep a transcript", isOn: binding.archive)
                        Stepper("Keep audio \(binding.wrappedValue.audioRetentionDays) days", value: binding.audioRetentionDays, in: 7...365, step: 7)
                            .disabled(!binding.wrappedValue.archive)
                        Toggle("Keep summaries at home", isOn: binding.summariesAtHome)
                            .disabled(!binding.wrappedValue.archive)
                    } header: {
                        Text("Transcript")
                    } footer: {
                        Text("Everything said near the speakers is transcribed on the home server and summarized each night. Audio is deleted after the time above; the text stays until you delete it. Summaries are written by Claude; \"at home\" uses the Qwen4 model on your network instead (private, but it misses more). Hold the speaker's play button to mute it.")
                    }
                    Section("Brain") {
                        Picker("Model", selection: binding.model) {
                            ForEach(Self.models, id: \.0) { Text($0.1).tag($0.0) }
                            if !Self.models.contains(where: { $0.0 == binding.wrappedValue.model }) {
                                Text(binding.wrappedValue.model).tag(binding.wrappedValue.model)
                            }
                        }
                        Picker("Thinking", selection: binding.effort) {
                            Text("Quick").tag("low")
                            Text("Normal").tag("medium")
                            Text("Careful").tag("high")
                        }
                        LabeledContent("Home") {
                            TextField("e.g. Richmond, BC", text: binding.location).multilineTextAlignment(.trailing)
                        }
                    }
                    if settings != saved {
                        Section {
                            Button("Save changes") { Task { await save() } }
                            Button("Discard", role: .cancel) { settings = saved }
                        }
                    }
                }
                Section {
                    ForEach(devices) { d in
                        VStack(alignment: .leading) {
                            Text(d.name + (d.id == me?.id ? " (this phone)" : ""))
                            Text("Last used \(d.lastSeen.date.formatted(.relative(presentation: .named)))").font(.caption).foregroundStyle(.secondary)
                        }
                        .swipeActions {
                            if d.id != me?.id {
                                Button("Remove", role: .destructive) { Task { await remove(d) } }
                            }
                        }
                    }
                } header: {
                    Text("Paired phones")
                } footer: {
                    Text("Swipe to remove a phone. To add one, open this app on it and pair.")
                }
                Section {
                    LabeledContent("Server", value: session.server)
                    Button("Unpair this phone", role: .destructive) { confirmUnpair = true }
                }
                ErrorBanner(message: error)
            }
            .navigationTitle("Settings")
            .confirmationDialog("Unpair this phone?", isPresented: $confirmUnpair, titleVisibility: .visible) {
                Button("Unpair", role: .destructive) { Task { await unpair() } }
            } message: {
                Text("You'll need a new code from the speaker to pair again.")
            }
            .refreshable { await load() }
            .task { await load() }
        }
    }

    private func sensitivityText(_ threshold: Double) -> String {
        switch threshold {
        case ..<0.15: "high"
        case ..<0.35: "normal"
        default: "low"
        }
    }

    private func load() async {
        guard let api = session.api else { return }
        if let s = await attempt(session, $error, { try await api.status() }) {
            me = s.device
            if settings == saved {
                settings = s.settings
            }
            saved = s.settings
        }
        if let d = await attempt(session, $error, { try await api.devices() }) { devices = d }
    }

    private func save() async {
        guard let api = session.api, let s = settings else { return }
        if let back = await attempt(session, $error, { try await api.save(s) }) {
            settings = back
            saved = back
        }
    }

    private func remove(_ d: Device) async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.deleteDevice(d.id) }
        await load()
    }

    private func unpair() async {
        if let api = session.api, let me {
            _ = try? await api.deleteDevice(me.id)
        }
        session.unpair()
    }
}
