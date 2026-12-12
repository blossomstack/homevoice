import SwiftUI

/// What Jarvis heard and said, newest first (the server keeps 30 days).
struct ConversationsView: View {
    @Environment(Session.self) private var session
    @State private var entries: [LogEntry] = []
    @State private var done = false
    @State private var error: String?
    @State private var confirmClear = false

    var body: some View {
        NavigationStack {
            List {
                if entries.isEmpty, error == nil {
                    ContentUnavailableView("Nothing yet", systemImage: "text.bubble", description: Text("Say \"Hey Jarvis\" to the speaker."))
                }
                ForEach(entries) { e in
                    EntryRow(entry: e)
                        .onAppear { if e.id == entries.last?.id { Task { await more() } } }
                }
                ErrorBanner(message: error)
            }
            .listStyle(.plain)
            .navigationTitle("Conversations")
            .toolbar {
                Button("Clear", role: .destructive) { confirmClear = true }.disabled(entries.isEmpty)
            }
            .confirmationDialog("Delete every conversation on the server?", isPresented: $confirmClear, titleVisibility: .visible) {
                Button("Delete all", role: .destructive) { Task { await clear() } }
            }
            .refreshable { await load() }
            .task { await load() }
        }
    }

    private func load() async {
        guard let api = session.api else { return }
        if let page = await attempt(session, $error, { try await api.conversations() }) {
            entries = page
            done = page.count < 100
        }
    }

    private func more() async {
        guard !done, let api = session.api, let last = entries.last else { return }
        if let page = await attempt(session, $error, { try await api.conversations(before: last.id) }) {
            entries += page
            done = page.count < 100
        }
    }

    private func clear() async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.clearConversations() }
        await load()
    }
}

struct EntryRow: View {
    let entry: LogEntry

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: icon).foregroundStyle(color).frame(width: 22)
            VStack(alignment: .leading, spacing: 3) {
                Text(text).foregroundStyle(entry.kind == "tool" || entry.kind == "quiet" ? .secondary : .primary)
                    .font(entry.kind == "tool" ? .caption.monospaced() : .body)
                Text("\(entry.at.date.formatted(.dateTime.weekday().hour().minute())) · \(entry.speaker)")
                    .font(.caption2).foregroundStyle(.tertiary)
            }
        }
        .padding(.vertical, 2)
    }

    private var text: String {
        entry.kind == "quiet" ? "Not meant for Jarvis: stayed quiet" : entry.text
    }

    private var icon: String {
        switch entry.kind {
        case "heard": "person.wave.2"
        case "said": "hifispeaker"
        case "tool": "wrench.adjustable"
        default: "speaker.slash"
        }
    }

    private var color: Color {
        switch entry.kind {
        case "heard": .blue
        case "said": .indigo
        default: .secondary
        }
    }
}
