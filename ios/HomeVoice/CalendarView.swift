import AuthenticationServices
import SwiftUI

/// The family's Google calendars: who's connected, and what's coming up.
struct CalendarView: View {
    @Environment(Session.self) private var session
    @Environment(\.webAuthenticationSession) private var webAuth
    @State private var info: CalendarInfo?
    @State private var events: Events?
    @State private var error: String?
    @State private var asking = false
    @State private var person = ""
    @State private var connecting = false

    var body: some View {
        NavigationStack {
            List {
                if let info, !info.configured {
                    Section {
                        Label("Google sign-in isn't set up on the server yet.", systemImage: "exclamationmark.circle")
                        Text("The server needs a Google Cloud OAuth client (see API.md). Once it's there, connect calendars here.")
                            .font(.footnote).foregroundStyle(.secondary)
                    }
                }
                Section {
                    ForEach(info?.accounts ?? []) { a in
                        VStack(alignment: .leading) {
                            Text(a.person)
                            Text(a.email).font(.caption).foregroundStyle(.secondary)
                        }
                        .swipeActions {
                            Button("Disconnect", role: .destructive) { Task { await disconnect(a) } }
                        }
                    }
                    Button {
                        person = ""
                        asking = true
                    } label: {
                        HStack {
                            Label("Connect a Google calendar", systemImage: "plus.circle")
                            if connecting { Spacer(); ProgressView() }
                        }
                    }
                    .disabled(info?.configured != true || connecting)
                } header: {
                    Text("Connected")
                } footer: {
                    Text("Each family member connects their own Google account. Potato can then answer \"what's on tomorrow?\" and add events when asked.")
                }
                if let events {
                    Section("Next 7 days") {
                        if events.events.isEmpty { Text("Nothing planned").foregroundStyle(.secondary) }
                        ForEach(events.events) { e in EventRow(event: e) }
                        ForEach(events.problems, id: \.self) { p in
                            Label(p, systemImage: "exclamationmark.triangle").font(.footnote).foregroundStyle(.orange)
                        }
                    }
                }
                ErrorBanner(message: error)
            }
            .navigationTitle("Calendar")
            .alert("Whose calendar is this?", isPresented: $asking) {
                TextField("e.g. Mom", text: $person)
                Button("Continue") { Task { await connect() } }
                Button("Cancel", role: .cancel) {}
            } message: {
                Text("Potato uses this name, as in \"add it to Mom's calendar\".")
            }
            .refreshable { await load() }
            .task { await load() }
        }
    }

    private func load() async {
        guard let api = session.api else { return }
        guard let i = await attempt(session, $error, { try await api.calendar() }) else { return }
        info = i
        if i.configured, !i.accounts.isEmpty {
            events = await attempt(session, $error) { try await api.events(days: 7) }
        } else {
            events = nil
        }
    }

    private func connect() async {
        let name = person.trimmingCharacters(in: .whitespaces)
        guard let api = session.api, !name.isEmpty else { return }
        connecting = true
        defer { connecting = false }
        guard let url = await attempt(session, $error, { try await api.connectCalendar(person: name) }) else { return }
        do {
            let back = try await webAuth.authenticate(using: url, callbackURLScheme: "homevoice", preferredBrowserSession: .ephemeral)
            let items = URLComponents(url: back, resolvingAgainstBaseURL: false)?.queryItems ?? []
            if items.first(where: { $0.name == "status" })?.value != "connected" {
                error = items.first(where: { $0.name == "message" })?.value ?? "Google didn't connect the calendar."
            }
        } catch ASWebAuthenticationSessionError.canceledLogin {
        } catch {
            self.error = error.localizedDescription
        }
        await load()
    }

    private func disconnect(_ a: CalendarAccount) async {
        guard let api = session.api else { return }
        _ = await attempt(session, $error) { try await api.disconnectCalendar(a.id) }
        await load()
    }
}

struct EventRow: View {
    let event: CalendarEvent

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(event.title)
            Text(when).font(.caption).foregroundStyle(.secondary)
            Text("\(event.person) · \(event.calendar)\(event.location.map { " · \($0)" } ?? "")")
                .font(.caption2).foregroundStyle(.tertiary)
        }
    }

    private var when: String {
        if event.allDay {
            let d = DateFormatter()
            d.dateFormat = "yyyy-MM-dd"
            return (d.date(from: event.start)?.formatted(.dateTime.weekday(.wide).month().day()) ?? event.start) + ", all day"
        }
        let f = ISO8601DateFormatter()
        guard let s = f.date(from: event.start) else { return event.start }
        let e = f.date(from: event.end)
        return s.formatted(.dateTime.weekday(.wide).month().day().hour().minute()) + (e.map { " – " + $0.formatted(date: .omitted, time: .shortened) } ?? "")
    }
}
