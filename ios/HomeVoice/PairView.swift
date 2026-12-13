import SwiftUI

/// Pairing: the speakers say a code out loud and you type it here.
struct PairView: View {
    @Environment(Session.self) private var session
    @State private var server = Session.defaultServer
    @State private var name = "iPhone"
    @State private var pairingId: String?
    @State private var code = ""
    @State private var busy = false
    @State private var error: String?
    @FocusState private var codeFocused: Bool

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    VStack(alignment: .leading, spacing: 8) {
                        Image(systemName: "hifispeaker.2.fill").font(.largeTitle).foregroundStyle(.indigo)
                        Text("Manage Potato").font(.title2.bold())
                        Text("Pair this phone with the Potato server at home. The speaker will say a 6-digit code out loud.")
                            .foregroundStyle(.secondary)
                    }
                    .padding(.vertical, 6)
                }
                if pairingId == nil {
                    Section {
                        LabeledContent("Server") {
                            TextField("Server address", text: $server)
                                .keyboardType(.URL)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                                .multilineTextAlignment(.trailing)
                        }
                        LabeledContent("Phone name") {
                            TextField("e.g. Mom's iPhone", text: $name).multilineTextAlignment(.trailing)
                        }
                    } footer: {
                        Text("The name shows up in Settings → Paired phones.")
                    }
                    Section {
                        Button {
                            Task { await start() }
                        } label: {
                            HStack {
                                Text("Pair")
                                if busy { Spacer(); ProgressView() }
                            }
                        }
                        .disabled(busy || server.isEmpty)
                    }
                } else {
                    Section {
                        TextField("6-digit code", text: $code)
                            .keyboardType(.numberPad)
                            .textContentType(.oneTimeCode)
                            .font(.title2.monospacedDigit())
                            .focused($codeFocused)
                            .onChange(of: code) { _, new in
                                if new.filter(\.isNumber).count == 6 { Task { await finish() } }
                            }
                    } header: {
                        Text("Listen to the speaker")
                    } footer: {
                        Text("It says the code twice. Didn't hear it?")
                    }
                    Section {
                        Button("Say it again") { Task { await start() } }.disabled(busy)
                        Button("Cancel", role: .cancel) {
                            pairingId = nil
                            code = ""
                        }
                    }
                }
                ErrorBanner(message: error)
            }
            .navigationTitle("Potato")
        }
    }

    private func start() async {
        busy = true
        defer { busy = false }
        error = nil
        guard let url = URL(string: server.trimmingCharacters(in: .whitespaces)) else {
            error = "That server address isn't valid."
            return
        }
        do {
            let r = try await API(base: url, token: nil).pairStart(name: name)
            pairingId = r.pairingId
            code = ""
            codeFocused = true
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func finish() async {
        guard let pairingId, let url = URL(string: server.trimmingCharacters(in: .whitespaces)) else { return }
        busy = true
        defer { busy = false }
        do {
            let r = try await API(base: url, token: nil).pairFinish(id: pairingId, code: code.filter(\.isNumber))
            session.paired(server: url.absoluteString, token: r.token)
        } catch let e as APIError where e.code == "expired" {
            self.pairingId = nil
            error = e.message
        } catch {
            self.error = error.localizedDescription
            code = ""
        }
    }
}
