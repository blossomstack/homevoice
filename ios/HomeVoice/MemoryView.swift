import SwiftUI

/// What Jarvis remembers about the family: it reads these before every conversation.
struct MemoryView: View {
    @Environment(Session.self) private var session
    @State private var notes: [Note] = []
    @State private var error: String?
    @State private var editing: Note?
    @State private var adding = false

    var body: some View {
        NavigationStack {
            List {
                Section {
                    if notes.isEmpty, error == nil {
                        Text("Nothing yet. Tell Jarvis \"remember that…\", or add a note here.").foregroundStyle(.secondary)
                    }
                    ForEach(notes) { n in
                        Button { editing = n } label: { Text(n.text) }.tint(.primary)
                    }
                    .onDelete { idx in
                        let gone = idx.map { notes[$0] }
                        notes.remove(atOffsets: idx)
                        Task { for n in gone { await delete(n) } }
                    }
                } footer: {
                    Text("Jarvis reads these before every conversation.")
                }
                ErrorBanner(message: error)
            }
            .navigationTitle("Memory")
            .toolbar {
                Button { adding = true } label: { Image(systemName: "plus") }
            }
            .sheet(isPresented: $adding) {
                NoteEditor(title: "New note", text: "") { text in await add(text) }
            }
            .sheet(item: $editing) { n in
                NoteEditor(title: "Edit note", text: n.text) { text in await edit(n, text) }
            }
            .refreshable { await load() }
            .task { await load() }
        }
    }

    private func load() async {
        guard let api = session.api else { return }
        if let n = await attempt(session, $error, { try await api.notes() }) { notes = n }
    }

    private func add(_ text: String) async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.addNote(text) }
        await load()
    }

    private func edit(_ n: Note, _ text: String) async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.editNote(n.id, text) }
        await load()
    }

    private func delete(_ n: Note) async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.deleteNote(n.id) }
    }
}

struct NoteEditor: View {
    let title: String
    @State var text: String
    let save: (String) async -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                TextField("e.g. Mia is allergic to peanuts", text: $text, axis: .vertical).lineLimit(3...8)
            }
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") {
                        Task {
                            await save(text)
                            dismiss()
                        }
                    }
                    .disabled(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
        .presentationDetents([.medium])
    }
}
