import SwiftUI

@main
struct HomeVoiceApp: App {
    @State private var session = Session()

    var body: some Scene {
        WindowGroup {
            Group {
                if session.isPaired {
                    RootView()
                } else {
                    PairView()
                }
            }
            .environment(session)
        }
    }
}

struct RootView: View {
    // Debug screenshots: `-hvTab <n>` opens on that tab.
    @State private var tab = UserDefaults.standard.integer(forKey: "hvTab")

    var body: some View {
        TabView(selection: $tab) {
            HomeView().tabItem { Label("Home", systemImage: "hifispeaker.2") }.tag(0)
            ConversationsView().tabItem { Label("Conversations", systemImage: "text.bubble") }.tag(1)
            MemoryView().tabItem { Label("Memory", systemImage: "brain.head.profile") }.tag(2)
            CalendarView().tabItem { Label("Calendar", systemImage: "calendar") }.tag(3)
            SettingsView().tabItem { Label("Settings", systemImage: "gearshape") }.tag(4)
        }
    }
}

/// Runs a call and turns failures into a message; an unpaired answer signs the phone out.
@MainActor
func attempt<T>(_ session: Session, _ message: Binding<String?>, _ work: () async throws -> T) async -> T? {
    do {
        let value = try await work()
        message.wrappedValue = nil
        return value
    } catch let e as APIError where e.isUnpaired {
        session.unpair()
    } catch is CancellationError {
    } catch let e as URLError where e.code == .cancelled {
    } catch {
        message.wrappedValue = error.localizedDescription
    }
    return nil
}

/// A red line under the list when something failed.
struct ErrorBanner: View {
    let message: String?
    var body: some View {
        if let message {
            Label(message, systemImage: "exclamationmark.triangle")
                .font(.footnote)
                .foregroundStyle(.red)
        }
    }
}

extension Int64 {
    var date: Date { Date(timeIntervalSince1970: TimeInterval(self)) }
}
