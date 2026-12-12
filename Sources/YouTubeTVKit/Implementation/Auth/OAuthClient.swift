import Foundation

struct DeviceCodeGrant: Equatable, Sendable {
    let deviceCode: String
    let userCode: String
    let verificationURL: URL
    let expiresAt: Date
    let pollInterval: TimeInterval
}

struct TokenGrant: Equatable, Sendable {
    let accessToken: String
    let refreshToken: String?
    let expiresAt: Date
}

enum OAuthError: Error, Equatable {
    /// The user has not approved the sign-in yet.
    case pending
    /// YouTube asked for a longer wait between attempts.
    case slowDown
    case declined
    case expired
    /// YouTube no longer accepts the refresh token.
    case sessionRejected
    case rejected(statusCode: Int?, message: String)
    case invalidResponse
}

/// The device sign-in flow of the YouTube TV app: YouTube shows a code, the user enters it on
/// another device, and this device exchanges it for a session.
struct OAuthClient: Sendable {
    let transport: any HTTPTransport
    let baseURL: URL
    let clientID: String
    let clientSecret: String
    let scope: String

    private static let deviceGrantType = "http://oauth.net/grant_type/device/1.0"
    private static let defaultVerificationURL = URL(string: "https://www.google.com/device")!

    private var endpoint: URL {
        baseURL.appendingPathComponent("o/oauth2")
    }

    func requestDeviceCode(deviceID: String, deviceModel: String, now: Date) async throws -> DeviceCodeGrant {
        let request = try HTTP.jsonRequest(
            url: endpoint.appendingPathComponent("device/code"),
            body: [
                "client_id": clientID,
                "scope": scope,
                "device_id": deviceID,
                "device_model": deviceModel,
            ]
        )
        let json = try await perform(request)
        guard let deviceCode = json["device_code"].string,
              let userCode = json["user_code"].string else {
            throw OAuthError.invalidResponse
        }
        let verificationURL = json["verification_url"].url
            ?? json["verification_uri"].url
            ?? json["verification_url_complete"].url
            ?? Self.defaultVerificationURL
        return DeviceCodeGrant(
            deviceCode: deviceCode,
            userCode: userCode,
            verificationURL: verificationURL,
            expiresAt: now.addingTimeInterval(json["expires_in"].double ?? 1800),
            pollInterval: max(1, json["interval"].double ?? 5)
        )
    }

    /// Asks for the session of a sign-in the user may or may not have approved yet.
    func exchangeDeviceCode(_ deviceCode: String, now: Date) async throws -> TokenGrant {
        let json = try await perform(
            try HTTP.jsonRequest(
                url: endpoint.appendingPathComponent("token"),
                body: [
                    "client_id": clientID,
                    "client_secret": clientSecret,
                    "code": deviceCode,
                    "grant_type": Self.deviceGrantType,
                ]
            )
        )
        return try token(from: json, now: now)
    }

    func refresh(_ refreshToken: String, now: Date) async throws -> TokenGrant {
        let json = try await perform(
            try HTTP.jsonRequest(
                url: endpoint.appendingPathComponent("token"),
                body: [
                    "client_id": clientID,
                    "client_secret": clientSecret,
                    "refresh_token": refreshToken,
                    "grant_type": "refresh_token",
                ]
            )
        )
        return try token(from: json, now: now)
    }

    /// Asks YouTube to forget a session. A session YouTube has already forgotten counts as revoked.
    func revoke(_ token: String) async throws {
        let request = HTTP.formRequest(url: endpoint.appendingPathComponent("revoke"), fields: ["token": token])
        _ = try await transport.send(request)
    }

    // MARK: - Responses

    /// YouTube reports a pending sign-in as a successful response with an error in its body,
    /// so the body is read before the status.
    private func perform(_ request: URLRequest) async throws -> JSON {
        let response: HTTPResponse
        do {
            response = try await transport.send(request)
        } catch {
            throw HTTP.mapTransportError(error)
        }
        return try Self.decode(response)
    }

    static func decode(_ response: HTTPResponse) throws -> JSON {
        let json = JSON(data: response.body)
        if let error = json["error"].string {
            switch error {
            case "authorization_pending":
                throw OAuthError.pending
            case "slow_down":
                throw OAuthError.slowDown
            case "access_denied":
                throw OAuthError.declined
            case "expired_token":
                throw OAuthError.expired
            case "invalid_grant":
                throw OAuthError.sessionRejected
            default:
                throw OAuthError.rejected(
                    statusCode: response.statusCode,
                    message: json["error_description"].string ?? error
                )
            }
        }
        guard (200..<300).contains(response.statusCode) else {
            throw OAuthError.rejected(statusCode: response.statusCode, message: errorText(in: json, fallback: response.body))
        }
        return json
    }

    private func token(from json: JSON, now: Date) throws -> TokenGrant {
        guard let accessToken = json["access_token"].string, !accessToken.isEmpty else {
            throw OAuthError.invalidResponse
        }
        return TokenGrant(
            accessToken: accessToken,
            refreshToken: json["refresh_token"].string,
            expiresAt: now.addingTimeInterval(json["expires_in"].double ?? 3600)
        )
    }

    private static func errorText(in json: JSON, fallback body: Data) -> String {
        json["error_description"].string
            ?? json["error"]["message"].string
            ?? String(data: body.prefix(300), encoding: .utf8)
            ?? ""
    }
}
