import Foundation
import Observation
import Security

/// Which server this phone talks to and its pairing token (kept in the Keychain).
@Observable
final class Session {
    static let defaultServer = "https://potato.lan.tthh.ca"

    var server: String
    private(set) var token: String?

    init() {
        server = UserDefaults.standard.string(forKey: "server") ?? Session.defaultServer
        token = Keychain.read("token")
        #if DEBUG
            // Screenshots in the simulator: `-hvServer <url> -hvToken <token>` skips pairing.
            if let s = UserDefaults.standard.string(forKey: "hvServer"), let t = UserDefaults.standard.string(forKey: "hvToken") {
                server = s
                token = t
            }
        #endif
    }

    var isPaired: Bool { token != nil }

    var api: API? {
        guard let url = URL(string: server) else { return nil }
        return API(base: url, token: token)
    }

    func paired(server: String, token: String) {
        self.server = server
        self.token = token
        UserDefaults.standard.set(server, forKey: "server")
        Keychain.write("token", token)
    }

    func unpair() {
        token = nil
        Keychain.delete("token")
    }
}

enum Keychain {
    private static let service = "app.blossomstack.homevoice"

    private static func query(_ key: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: key]
    }

    static func read(_ key: String) -> String? {
        var q = query(key)
        q[kSecReturnData as String] = true
        var out: AnyObject?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let data = out as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    static func write(_ key: String, _ value: String) {
        delete(key)
        var q = query(key)
        q[kSecValueData as String] = Data(value.utf8)
        q[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlock
        SecItemAdd(q as CFDictionary, nil)
    }

    static func delete(_ key: String) {
        SecItemDelete(query(key) as CFDictionary)
    }
}
