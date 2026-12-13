import AVFoundation
import SwiftUI

/// The day at home: the summary, everything said near the speakers, and the talks with Potato.
struct TodayView: View {
    enum Mode: String, CaseIterable { case everything = "Everything", potato = "With Potato" }

    @Environment(Session.self) private var session
    @State private var mode = Mode.everything
    @State private var date = Date()
    @State private var transcript: [Utterance] = []
    @State private var summary: SummaryState?
    @State private var query = ""
    @State private var results: [Utterance]?
    @State private var error: String?
    @State private var player: AVAudioPlayer?
    @State private var playing: Int64?
    @State private var confirmDelete = false

    private var day: String {
        let f = DateFormatter()
        f.dateFormat = "yyyy-MM-dd"
        return f.string(from: date)
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                Picker("Show", selection: $mode) {
                    ForEach(Mode.allCases, id: \.self) { Text($0.rawValue) }
                }
                .pickerStyle(.segmented)
                .padding(.horizontal)
                .padding(.bottom, 6)
                if mode == .potato {
                    ConversationsList()
                } else {
                    everything
                }
            }
            .navigationTitle("Today")
            .navigationBarTitleDisplayMode(.inline)
        }
    }

    private var everything: some View {
        List {
            if let results {
                Section("Matches for \"\(query)\"") {
                    if results.isEmpty { Text("Nothing found").foregroundStyle(.secondary) }
                    ForEach(results) { u in line(u, showDay: true) }
                }
            } else {
                Section {
                    DatePicker("Day", selection: $date, in: ...Date(), displayedComponents: .date)
                }
                Section {
                    summaryView
                } header: {
                    Text("Summary")
                }
                Section {
                    if transcript.isEmpty, error == nil {
                        Text("Nothing was heard this day.").foregroundStyle(.secondary)
                    }
                    ForEach(transcript) { u in line(u, showDay: false) }
                } header: {
                    Text("What was said")
                } footer: {
                    if !transcript.isEmpty {
                        Text("Tap a line to hear it. Audio is kept for \(retentionText); the text stays until you delete it.")
                    }
                }
            }
            ErrorBanner(message: error)
        }
        .searchable(text: $query, prompt: "Search every day")
        .onSubmit(of: .search) { Task { await search() } }
        .onChange(of: query) { _, q in if q.isEmpty { results = nil } }
        .toolbar {
            Menu {
                Button("Delete this day", systemImage: "trash", role: .destructive) { confirmDelete = true }
                    .disabled(transcript.isEmpty)
            } label: {
                Image(systemName: "ellipsis.circle")
            }
        }
        .confirmationDialog("Delete everything recorded on \(day)?", isPresented: $confirmDelete, titleVisibility: .visible) {
            Button("Delete the day", role: .destructive) { Task { await deleteDay() } }
        } message: {
            Text("The text and the audio are deleted from the server.")
        }
        .refreshable { await load() }
        .task(id: day) { await load() }
    }

    @ViewBuilder
    private var summaryView: some View {
        if let s = summary?.summary {
            Text(LocalizedStringKey(s.text)).font(.callout)
            Text("Written \(s.createdAt.date.formatted(date: .omitted, time: .shortened)) by \(s.model)")
                .font(.caption2).foregroundStyle(.tertiary)
        } else if summary?.running != true {
            Text("Not written yet. Potato writes it every night at 11:50 pm.").foregroundStyle(.secondary).font(.callout)
        }
        Button {
            Task { await summarize() }
        } label: {
            HStack {
                Text(summary?.summary == nil ? "Summarize now" : "Summarize again")
                if summary?.running == true {
                    Spacer()
                    ProgressView()
                    Text("about a minute").font(.caption).foregroundStyle(.secondary)
                }
            }
        }
        .disabled(summary?.running == true || transcript.isEmpty)
    }

    private func line(_ u: Utterance, showDay: Bool) -> some View {
        let potato = u.who == "potato"
        return Button {
            if !potato { Task { await play(u) } }
        } label: {
            HStack(alignment: .top, spacing: 10) {
                Text(u.start, format: showDay ? .dateTime.month().day().hour().minute() : .dateTime.hour().minute())
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.secondary)
                    .frame(width: showDay ? 92 : 52, alignment: .leading)
                VStack(alignment: .leading, spacing: 2) {
                    if potato {
                        Text("Potato").font(.caption2.weight(.semibold)).foregroundStyle(.orange)
                    }
                    Text(u.text ?? "").foregroundStyle(potato ? .secondary : .primary)
                }
                Spacer(minLength: 0)
                if playing == u.id { Image(systemName: "speaker.wave.2.fill").foregroundStyle(.tint) }
            }
        }
        .tint(.primary)
    }

    private var retentionText: String {
        "\(statusRetention ?? 90) days"
    }

    @State private var statusRetention: Int?

    private func load() async {
        guard let api = session.api else { return }
        results = nil
        if let t = await attempt(session, $error, { try await api.transcript(day: day) }) { transcript = t.utterances }
        if let s = await attempt(session, $error, { try await api.summary(day: day) }) { summary = s }
        if let st = await attempt(session, $error, { try await api.status() }) { statusRetention = st.settings.audioRetentionDays }
    }

    private func summarize() async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.makeSummary(day: day) }
        // Qwen4 on the LAN takes up to a few minutes: poll until it's done.
        for _ in 0..<120 {
            if let s = await attempt(session, $error, { try await api.summary(day: day) }) {
                summary = s
                if !s.running { break }
            }
            try? await Task.sleep(for: .seconds(3))
        }
    }

    private func search() async {
        let q = query.trimmingCharacters(in: .whitespaces)
        guard let api = session.api, !q.isEmpty else { return }
        results = await attempt(session, $error) { try await api.searchTranscript(q) }
    }

    private func play(_ u: Utterance) async {
        if playing == u.id {
            player?.stop()
            playing = nil
            return
        }
        guard let api = session.api, let data = await attempt(session, $error, { try await api.utteranceAudio(u.id) }) else { return }
        do {
            try AVAudioSession.sharedInstance().setCategory(.playback)
            let p = try AVAudioPlayer(data: data)
            p.play()
            player = p
            playing = u.id
            try? await Task.sleep(for: .seconds(p.duration))
            if playing == u.id { playing = nil }
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func deleteDay() async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.deleteDay(day) }
        await load()
    }
}
