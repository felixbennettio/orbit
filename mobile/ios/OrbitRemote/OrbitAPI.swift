import Foundation
import Security

struct RemoteSession: Decodable, Identifiable, Hashable {
    let id: String
    let label: String
    let active: Bool
}

struct RemoteEvent: Decodable, Identifiable {
    let seq: UInt64
    let kind: String
    var text: String
    var id: UInt64 { seq }
}

struct RemoteApproval: Decodable, Identifiable {
    let id: String
    let title: String
    let allow: Bool
    let deny: Bool
}

struct EventBatch: Decodable {
    let events: [RemoteEvent]
    let cursor: UInt64
    let reset: Bool
    let active: Bool
    let approval: RemoteApproval?
}

enum RemoteError: LocalizedError {
    case configuration, response, rejected(Int), storage

    var errorDescription: String? {
        switch self {
        case .configuration: return "Enter an HTTPS server address and access token."
        case .response: return "The service returned an unexpected response."
        case .rejected(401): return "The access token was rejected."
        case .rejected(404): return "This session is no longer available."
        case .rejected(409): return "The session or approval changed. Refresh and try again."
        case .rejected(504): return "Pi has not confirmed the action. Check the conversation before retrying."
        case .rejected(let status): return "The service reported HTTP \(status)."
        case .storage: return "The access token could not be stored in Keychain."
        }
    }
}

final class NoRedirects: NSObject, URLSessionTaskDelegate, Sendable {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

struct OrbitAPI: Sendable {
    private static let client = URLSession(configuration: .ephemeral, delegate: NoRedirects(), delegateQueue: nil)
    private let base: URL
    private let token: String

    init(endpoint: String, token: String) throws {
        let address = endpoint.trimmingCharacters(in: .whitespacesAndNewlines)
        let key = token.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let components = URLComponents(string: address),
              components.scheme?.lowercased() == "https", components.host?.isEmpty == false,
              components.user == nil, components.password == nil, components.query == nil,
              components.fragment == nil, let url = components.url,
              !key.isEmpty, !key.contains(where: { $0.isWhitespace }) else {
            throw RemoteError.configuration
        }
        self.base = url
        self.token = key
    }

    func sessions() async throws -> [RemoteSession] {
        struct Result: Decodable { let sessions: [RemoteSession] }
        return try JSONDecoder().decode(Result.self, from: await request("sessions")).sessions
    }

    func events(id: String, after: UInt64) async throws -> EventBatch {
        try JSONDecoder().decode(EventBatch.self, from: await request("sessions/\(id)/events", query: "after=\(after)"))
    }

    func send(id: String, action: String, text: String? = nil, approvalID: String? = nil) async throws {
        struct Body: Encodable { let action: String; let text: String?; let approvalId: String? }
        let data = try JSONEncoder().encode(Body(action: action, text: text, approvalId: approvalID))
        _ = try await request("sessions/\(id)/commands", body: data)
    }

    private func request(_ path: String, query: String? = nil, body: Data? = nil) async throws -> Data {
        var url = base.appending(path: "v1/\(path)")
        if let query {
            guard var components = URLComponents(url: url, resolvingAgainstBaseURL: false) else { throw RemoteError.configuration }
            components.percentEncodedQuery = query
            guard let target = components.url else { throw RemoteError.configuration }
            url = target
        }
        var request = URLRequest(url: url, timeoutInterval: 30)
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        if let body {
            request.httpMethod = "POST"
            request.httpBody = body
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        let (data, response) = try await Self.client.data(for: request)
        guard let response = response as? HTTPURLResponse else { throw RemoteError.response }
        guard (200..<300).contains(response.statusCode) else { throw RemoteError.rejected(response.statusCode) }
        return data
    }
}

enum AccessKey {
    private static var query: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "dev.orbit.pi.remote",
         kSecAttrAccount as String: "access-token"]
    }

    static func read() -> String {
        var readQuery = query
        readQuery[kSecReturnData as String] = true
        var value: CFTypeRef?
        guard SecItemCopyMatching(readQuery as CFDictionary, &value) == errSecSuccess,
              let data = value as? Data else { return "" }
        return String(decoding: data, as: UTF8.self)
    }

    static func save(_ token: String) throws {
        let changes = [kSecValueData as String: Data(token.utf8)]
        let updated = SecItemUpdate(query as CFDictionary, changes as CFDictionary)
        if updated == errSecSuccess { return }
        guard updated == errSecItemNotFound else { throw RemoteError.storage }
        var record = query.merging(changes) { _, new in new }
        record[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        guard SecItemAdd(record as CFDictionary, nil) == errSecSuccess else { throw RemoteError.storage }
    }
}
