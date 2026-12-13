import Foundation

// The server's management API (API.md at the repo root).

struct Device: Codable, Identifiable, Hashable {
    let id: Int64
    let name: String
    let createdAt: Int64
    let lastSeen: Int64
}

struct Speaker: Codable, Identifiable, Hashable {
    var id: String { name }
    let name: String
    let connectedAt: Int64
    let state: String
    let volume: Int
    let muted: Bool
}

struct TimerInfo: Codable, Identifiable, Hashable {
    var id: String { label }
    let label: String
    let secondsLeft: Int64
}

struct Settings: Codable, Equatable {
    var speakingSpeed: Double
    var wakeThreshold: Double
    var model: String
    var effort: String
    var location: String
    var defaultVolume: Int
    var archive: Bool
    var audioRetentionDays: Int
    var summariesAtHome: Bool
}

struct CalendarAccount: Codable, Identifiable, Hashable {
    let id: Int64
    let person: String
    let email: String
    let createdAt: Int64
}

struct CalendarInfo: Codable {
    let configured: Bool
    let accounts: [CalendarAccount]
}

struct Status: Codable {
    let device: Device
    let speakers: [Speaker]
    let timers: [TimerInfo]
    let settings: Settings
    let calendar: CalendarInfo
}

struct Note: Codable, Identifiable, Hashable {
    let id: Int64
    let text: String
    let createdAt: Int64
}

struct LogEntry: Codable, Identifiable, Hashable {
    let id: Int64
    let at: Int64
    let speaker: String
    let kind: String
    let text: String
}

struct Utterance: Codable, Identifiable, Hashable {
    let id: Int64
    let speaker: String
    /// "room" or "potato"
    let who: String
    let startMs: Int64
    let endMs: Int64
    let text: String?
    var start: Date { Date(timeIntervalSince1970: TimeInterval(startMs) / 1000) }
}

struct Transcript: Codable {
    let day: String
    let utterances: [Utterance]
}

struct DaySummary: Codable, Hashable {
    let day: String
    let text: String
    let model: String
    let createdAt: Int64
}

struct SummaryState: Codable {
    let day: String
    let summary: DaySummary?
    let running: Bool
}

struct Missed: Codable, Identifiable, Hashable {
    var id: String { file }
    let file: String
    let raw: String
    let speaker: String
    let at: Int64
}

struct CalendarEvent: Codable, Identifiable, Hashable {
    var id: String { "\(person)|\(calendar)|\(title)|\(start)" }
    let person: String
    let calendar: String
    let title: String
    let start: String
    let end: String
    let allDay: Bool
    let location: String?
}

struct Events: Codable {
    let events: [CalendarEvent]
    let problems: [String]
}

struct TestLine: Codable, Hashable {
    let n: Int
    let station: String
    let hint: String
    let text: String
    let echo: Bool
    /// Seconds to stay quiet after starting before reading.
    let wait: Double
}

struct Take: Codable, Hashable {
    let seconds: Double
    let channels: Int
    let noiseDb: Double
    let speechDb: Double
    let peakDb: Double
    let clipped: Bool
}

struct HeardText: Codable, Hashable {
    let variant: String
    let text: String
    let errors: Int
    let words: Int
    let woke: Bool
}

struct TakeScore: Codable, Hashable {
    let n: Int
    let heard: [HeardText]
}

struct StationScore: Codable, Hashable {
    let station: String
    let errorRate: Double
}

struct VariantScore: Codable, Hashable, Identifiable {
    var id: String { name }
    let name: String
    let label: String
    let live: Bool
    let errorRate: Double
    let stations: [StationScore]
    let woke: Int
    let wakeLines: Int
    let falseWakes: Int
}

struct TestScore: Codable, Hashable {
    let createdMs: Int64
    /// Best first.
    let variants: [VariantScore]
    let takes: [TakeScore]
}

struct VoiceTest: Codable, Identifiable, Hashable {
    let id: String
    let speaker: String
    let createdMs: Int64
    let lines: [TestLine]
    let takes: [Int: Take]
    let score: TestScore?
    let error: String?
    let scoring: Bool
}

struct APIError: LocalizedError {
    let status: Int
    let code: String
    let message: String
    var errorDescription: String? { message }
    var isUnpaired: Bool { status == 401 }
}

/// One server, one paired phone. Snake-case JSON on the wire.
struct API {
    let base: URL
    let token: String?

    static let decoder: JSONDecoder = {
        let d = JSONDecoder()
        d.keyDecodingStrategy = .convertFromSnakeCase
        return d
    }()

    static let encoder: JSONEncoder = {
        let e = JSONEncoder()
        e.keyEncodingStrategy = .convertToSnakeCase
        return e
    }()

    private func request(_ method: String, _ path: String, query: [URLQueryItem] = [], body: (any Encodable)? = nil) async throws -> Data {
        var url = base.appending(path: path)
        if !query.isEmpty { url.append(queryItems: query) }
        var req = URLRequest(url: url, timeoutInterval: 20)
        req.httpMethod = method
        if let token { req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
        if let body {
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
            req.httpBody = try API.encoder.encode(body)
        }
        let (data, resp) = try await URLSession.shared.data(for: req)
        let status = (resp as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            struct Body: Decodable { let error: String; let message: String }
            let b = try? API.decoder.decode(Body.self, from: data)
            throw APIError(status: status, code: b?.error ?? "http_\(status)", message: b?.message ?? "The server answered \(status).")
        }
        return data
    }

    private func call<T: Decodable>(_ method: String, _ path: String, query: [URLQueryItem] = [], body: (any Encodable)? = nil) async throws -> T {
        try API.decoder.decode(T.self, from: try await request(method, path, query: query, body: body))
    }

    private func send(_ method: String, _ path: String, body: (any Encodable)? = nil) async throws {
        _ = try await request(method, path, body: body)
    }

    // Pairing

    struct PairStart: Decodable { let pairingId: String; let expiresIn: Int }
    struct PairFinish: Decodable { let token: String; let device: Device }

    func pairStart(name: String) async throws -> PairStart {
        try await call("POST", "api/pair/start", body: ["name": name])
    }

    func pairFinish(id: String, code: String) async throws -> PairFinish {
        try await call("POST", "api/pair/finish", body: ["pairing_id": id, "code": code])
    }

    // Status, settings, speakers, timers

    func status() async throws -> Status { try await call("GET", "api/status") }

    func save(_ settings: Settings) async throws -> Settings { try await call("PUT", "api/settings", body: settings) }

    func setVolume(_ speaker: String, _ value: Int) async throws {
        try await send("POST", "api/speakers/\(speaker)/volume", body: ["value": value])
    }

    func setMuted(_ speaker: String, _ muted: Bool) async throws {
        try await send("POST", "api/speakers/\(speaker)/mute", body: ["muted": muted])
    }

    func say(_ speaker: String, _ text: String) async throws {
        try await send("POST", "api/speakers/\(speaker)/say", body: ["text": text])
    }

    func cancelTimer(_ label: String) async throws { try await send("POST", "api/timers/cancel", body: ["label": label]) }

    // Memory

    func notes() async throws -> [Note] { try await call("GET", "api/memory") }
    func addNote(_ text: String) async throws -> Note { try await call("POST", "api/memory", body: ["text": text]) }
    func editNote(_ id: Int64, _ text: String) async throws { try await send("PUT", "api/memory/\(id)", body: ["text": text]) }
    func deleteNote(_ id: Int64) async throws { try await send("DELETE", "api/memory/\(id)") }

    // Conversations

    func conversations(before: Int64? = nil, limit: Int = 100) async throws -> [LogEntry] {
        var q = [URLQueryItem(name: "limit", value: String(limit))]
        if let before { q.append(URLQueryItem(name: "before", value: String(before))) }
        return try await call("GET", "api/conversations", query: q)
    }

    func clearConversations() async throws { try await send("DELETE", "api/conversations") }

    // Transcript and summaries (day = YYYY-MM-DD, local to the server)

    func transcript(day: String) async throws -> Transcript {
        try await call("GET", "api/transcript", query: [URLQueryItem(name: "day", value: day)])
    }

    func searchTranscript(_ q: String) async throws -> [Utterance] {
        try await call("GET", "api/transcript/search", query: [URLQueryItem(name: "q", value: q)])
    }

    func utteranceAudio(_ id: Int64) async throws -> Data { try await request("GET", "api/transcript/\(id)/audio") }

    func deleteDay(_ day: String) async throws {
        _ = try await request("DELETE", "api/transcript", query: [URLQueryItem(name: "day", value: day)])
    }

    func summary(day: String) async throws -> SummaryState {
        try await call("GET", "api/summary", query: [URLQueryItem(name: "day", value: day)])
    }

    func makeSummary(day: String) async throws {
        _ = try await request("POST", "api/summary", query: [URLQueryItem(name: "day", value: day)])
    }

    // Missed wakes

    func missed() async throws -> [Missed] { try await call("GET", "api/missed") }
    func missedAudio(_ file: String) async throws -> Data { try await request("GET", "api/missed/\(file)") }
    func deleteMissed(_ file: String) async throws { try await send("DELETE", "api/missed/\(file)") }

    // Voice test

    func voiceTests() async throws -> [VoiceTest] { try await call("GET", "api/voicetests") }
    func newVoiceTest() async throws -> VoiceTest { try await call("POST", "api/voicetests", body: [String: String]()) }
    func voiceTest(_ id: String) async throws -> VoiceTest { try await call("GET", "api/voicetests/\(id)") }
    func deleteVoiceTest(_ id: String) async throws { try await send("DELETE", "api/voicetests/\(id)") }
    func startTake(_ id: String, _ n: Int) async throws { try await send("POST", "api/voicetests/\(id)/takes/\(n)/start") }
    func stopTake(_ id: String, _ n: Int) async throws -> Take { try await call("POST", "api/voicetests/\(id)/takes/\(n)/stop") }
    func scoreVoiceTest(_ id: String) async throws { try await send("POST", "api/voicetests/\(id)/score") }
    func takeAudio(_ id: String, _ n: Int, variant: String) async throws -> Data {
        try await request("GET", "api/voicetests/\(id)/takes/\(n)/audio", query: [URLQueryItem(name: "variant", value: variant)])
    }

    // Phones

    func devices() async throws -> [Device] { try await call("GET", "api/devices") }
    func deleteDevice(_ id: Int64) async throws { try await send("DELETE", "api/devices/\(id)") }

    // Calendar

    func calendar() async throws -> CalendarInfo { try await call("GET", "api/calendar") }

    func connectCalendar(person: String) async throws -> URL {
        struct R: Decodable { let url: URL }
        let r: R = try await call("POST", "api/calendar/connect", body: ["person": person])
        return r.url
    }

    func events(days: Int = 7) async throws -> Events {
        try await call("GET", "api/calendar/events", query: [URLQueryItem(name: "days", value: String(days))])
    }

    func disconnectCalendar(_ id: Int64) async throws { try await send("DELETE", "api/calendar/\(id)") }
}
