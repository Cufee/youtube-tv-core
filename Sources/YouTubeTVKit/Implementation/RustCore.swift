import Foundation
import YouTubeTVCore

/// Calls the portable Rust core through its C ABI. The core owns the protocol shapes; the host
/// owns sessions, the JavaScript solver and the player.
enum RustCore {
    static func call(_ request: [String: Any]) async throws -> Data {
        let body = try JSONSerialization.data(withJSONObject: request)
        return try await Task.detached(priority: .userInitiated) {
            let text = String(decoding: body, as: UTF8.self)
            guard let answer = yttv_call(text) else {
                throw YouTubeTVError.invalidResponse
            }
            defer { yttv_string_free(answer) }
            return Data(String(cString: answer).utf8)
        }.value
    }

    static func object(from data: Data) throws -> JSON {
        let json = JSON(data: data)
        guard json["ok"].bool == true else {
            throw YouTubeTVError.requestFailed(
                statusCode: json["error"]["status"].int,
                message: json["error"]["message"].string ?? "The Rust core refused the request."
            )
        }
        return json["result"]
    }
}
