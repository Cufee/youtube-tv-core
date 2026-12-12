import Dispatch
import Foundation
import JavaScriptCore

/// A playback extension script and where it came from.
struct PlaybackExtensionScript: Sendable {
    let source: String
    let origin: String
}

/// Runs playback extensions.
///
/// An extension is JavaScript that defines `YouTubeResolverPlugin` with an `id`, `name`, `version`
/// and a `resolve(videoID, maxHeight)` function. The function returns a JSON description of the
/// streams it found, or of why it found none. Its only way to reach the network is `hostFetch`,
/// which never carries a sign-in.
enum PlaybackExtensionRuntime {
    struct Metadata: Hashable, Sendable {
        let id: String
        let name: String
        let version: String
    }

    private static let queueLabel = "YouTubeTVKit.playback-extension"

    /// Reads what a script declares about itself. Nil when the script fails to load or defines no resolver.
    static func inspect(_ source: String) async -> Metadata? {
        await withCheckedContinuation { continuation in
            DispatchQueue(label: queueLabel).async {
                continuation.resume(returning: readMetadata(source))
            }
        }
    }

    /// Runs an extension for a video and returns the JSON it produced.
    static func resolve(
        _ script: PlaybackExtensionScript,
        videoID: String,
        maxHeight: Int,
        transport: any HTTPTransport,
        timeout: TimeInterval
    ) async throws -> JSON {
        let outcome = PlaybackOutcome()
        let output: String = try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                outcome.attach(continuation)
                // A queue per run keeps an extension that never returns from blocking later ones.
                DispatchQueue(label: queueLabel).async {
                    outcome.finish(Result {
                        try execute(script.source, videoID: videoID, maxHeight: maxHeight, transport: transport)
                    })
                }
                Task {
                    try? await Task.sleep(for: .seconds(timeout))
                    outcome.finish(.failure(
                        YouTubeTVError.playbackExtensionFailed(
                            "The playback extension did not answer within \(Int(timeout)) seconds."
                        )
                    ))
                }
            }
        } onCancel: {
            outcome.finish(.failure(CancellationError()))
        }
        let json = JSON(data: Data(output.utf8))
        guard json.hasObjectValue else {
            throw YouTubeTVError.invalidResponse
        }
        return json
    }

    // MARK: - Script

    private static func readMetadata(_ source: String) -> Metadata? {
        guard let context = JSContext() else { return nil }
        let failure = Box<String?>(nil)
        context.exceptionHandler = { _, exception in failure.set(exception?.toString()) }
        context.evaluateScript(source)
        guard failure.value == nil, let plugin = plugin(in: context) else { return nil }
        return Metadata(
            id: plugin.objectForKeyedSubscript("id")?.toString() ?? "unknown",
            name: plugin.objectForKeyedSubscript("name")?.toString() ?? "Playback extension",
            version: plugin.objectForKeyedSubscript("version")?.toString() ?? "0.0.0"
        )
    }

    private static func execute(_ source: String, videoID: String, maxHeight: Int, transport: any HTTPTransport) throws -> String {
        guard let virtualMachine = JSVirtualMachine(), let context = JSContext(virtualMachine: virtualMachine) else {
            throw YouTubeTVError.playbackExtensionFailed("JavaScript could not be started.")
        }
        let failure = Box<String?>(nil)
        context.exceptionHandler = { _, exception in failure.set(exception?.toString() ?? "Unknown script error") }
        context.setObject(FetchBridge(transport: transport).block, forKeyedSubscript: "hostFetch" as NSString)

        context.evaluateScript(source)
        if let message = failure.value {
            throw YouTubeTVError.playbackExtensionFailed(Self.readable(message))
        }
        guard let plugin = plugin(in: context) else {
            throw YouTubeTVError.playbackExtensionFailed("The script does not define YouTubeResolverPlugin.resolve.")
        }
        let result = plugin.objectForKeyedSubscript("resolve").call(withArguments: [videoID, maxHeight])
        if let message = failure.value {
            throw YouTubeTVError.playbackExtensionFailed(Self.readable(message))
        }
        guard let output = result?.toString(), !output.isEmpty, output != "undefined" else {
            throw YouTubeTVError.invalidResponse
        }
        return output
    }

    /// JavaScript reports an error as "Error: message"; the message is what a reader needs.
    private static func readable(_ message: String) -> String {
        message.hasPrefix("Error: ") ? String(message.dropFirst("Error: ".count)) : message
    }

    private static func plugin(in context: JSContext) -> JSValue? {
        guard let plugin = context.objectForKeyedSubscript("YouTubeResolverPlugin"),
              !plugin.isUndefined,
              plugin.hasProperty("resolve") else {
            return nil
        }
        return plugin
    }

    // MARK: - Network access

    /// The only network access an extension has: plain requests without any sign-in.
    private final class FetchBridge: @unchecked Sendable {
        let block: @convention(block) (String) -> String

        init(transport: any HTTPTransport) {
            block = { requestJSON in Self.perform(requestJSON, transport: transport) }
        }

        private static func perform(_ requestJSON: String, transport: any HTTPTransport) -> String {
            func reply(_ status: Int, _ body: String = "", error: String? = nil) -> String {
                var dictionary: [String: Any] = ["status": status, "body": body]
                if let error {
                    dictionary["error"] = error
                }
                guard let data = try? JSONSerialization.data(withJSONObject: dictionary),
                      let text = String(data: data, encoding: .utf8) else {
                    return "{\"status\":0,\"body\":\"\",\"error\":\"The response could not be encoded.\"}"
                }
                return text
            }

            guard let data = requestJSON.data(using: .utf8),
                  let request = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let urlString = request["url"] as? String,
                  let url = URL(string: urlString) else {
                return reply(0, error: "The request could not be read.")
            }
            let scheme = url.scheme?.lowercased() ?? ""
            let host = url.host?.lowercased() ?? ""
            let isLoopback = scheme == "http" && ["127.0.0.1", "localhost", "::1"].contains(host)
            guard scheme == "https" || isLoopback else {
                return reply(0, error: "Blocked non-HTTPS URL")
            }

            let timeout = min(20, max(3, (request["timeoutSeconds"] as? Double) ?? 12))
            var urlRequest = URLRequest(url: url, timeoutInterval: timeout)
            urlRequest.httpMethod = (request["method"] as? String) ?? "GET"
            for (name, value) in (request["headers"] as? [String: String]) ?? [:]
            where name.caseInsensitiveCompare("Authorization") != .orderedSame {
                urlRequest.setValue(value, forHTTPHeaderField: name)
            }
            urlRequest.httpBody = (request["body"] as? String)?.data(using: .utf8)

            let response = Box<HTTPResponse?>(nil)
            let semaphore = DispatchSemaphore(value: 0)
            let task = Task<Void, Never> {
                response.set(try? await transport.send(urlRequest))
                semaphore.signal()
            }
            if semaphore.wait(timeout: .now() + timeout + 2) == .timedOut {
                task.cancel()
                return reply(0, error: "Request timed out")
            }
            guard let received = response.value else {
                return reply(0, error: "The request failed.")
            }
            return reply(received.statusCode, String(decoding: received.body, as: UTF8.self))
        }
    }

    /// Lets the extension's result, a timeout or a cancellation end a run, whichever comes first.
    private final class PlaybackOutcome: @unchecked Sendable {
        private let lock = NSLock()
        private var continuation: CheckedContinuation<String, any Error>?
        private var result: Result<String, any Error>?

        func attach(_ continuation: CheckedContinuation<String, any Error>) {
            lock.withLock {
                self.continuation = continuation
                if let result {
                    continuation.resume(with: result)
                }
            }
        }

        func finish(_ result: Result<String, any Error>) {
            lock.withLock {
                guard self.result == nil else { return }
                self.result = result
                continuation?.resume(with: result)
            }
        }
    }

    private final class Box<Value>: @unchecked Sendable {
        private let lock = NSLock()
        private var stored: Value

        init(_ value: Value) {
            stored = value
        }

        var value: Value {
            lock.withLock { stored }
        }

        func set(_ value: Value) {
            lock.withLock { stored = value }
        }
    }
}

/// Turns what a playback extension reports into a `YouTubeTVPlayback`.
enum PlaybackExtensionOutput {
    /// What YouTube credits a watch to the account by, from an answer that found streams or
    /// refused them. Nil when the answer named none.
    static func tracking(from output: JSON) -> YouTubeTVWatchTracking? {
        let videoID = output["videoId"].string ?? ""
        return output["watchtimeUrl"].string.flatMap {
            YouTubeTVWatchTracking(videoID: videoID, watchtimeAddress: $0)
        }
    }

    /// The streams an extension found, or the reason it found none.
    static func playback(
        from output: JSON,
        resolvedBy: YouTubeTVPlaybackExtension,
        now: Date,
        transport: (any HTTPTransport)? = nil
    ) async throws -> YouTubeTVPlayback {
        if output.hasKey("error") {
            throw failure(code: output["error"]["code"].string ?? "format_unavailable", message: output["error"]["message"].string)
        }
        guard output.hasKey("primaryFormat") else {
            throw YouTubeTVError.invalidResponse
        }

        var manifest: YouTubeTVHLSManifest?
        var formats: [YouTubeTVStreamFormat] = []
        var requestHeaders: [String: String] = [:]
        for (index, entry) in ([output["primaryFormat"]] + output["alternateFormats"].array).enumerated() {
            guard let url = entry["url"].url else { continue }
            requestHeaders.merge(entry["headers"].object.compactMapValues(\.string)) { _, incoming in incoming }
            let isHLS = entry["isHLS"].bool
                ?? entry["mimeType"].string?.lowercased().contains("mpegurl")
                ?? (url.pathExtension == "m3u8")
            let height = entry["height"].int
            let fps = entry["fps"].double
            if isHLS {
                if manifest == nil {
                    // The extension reports a manifest even when its own probe failed. Verify it
                    // as the host will open it, rather than trusting the reported URL alone.
                    if let transport, height == nil {
                        var request = URLRequest(url: url)
                        request.httpMethod = "GET"
                        request.setValue("bytes=0-1023", forHTTPHeaderField: "Range")
                        for (name, value) in entry["headers"].object.compactMapValues(\.string) {
                            request.setValue(value, forHTTPHeaderField: name)
                        }
                        guard let response = try? await transport.send(request),
                              (200..<300).contains(response.statusCode),
                              String(decoding: response.body, as: UTF8.self).contains("#EXTM3U") else {
                            continue
                        }
                    }
                    manifest = YouTubeTVHLSManifest(url: url, maxHeight: height, maxFPS: fps)
                }
                continue
            }
            let mimeType = entry["mimeType"].string ?? ""
            let videoCodec = entry["videoCodec"].string
            let audioCodec = entry["audioCodec"].string
            let content: YouTubeTVStreamFormat.Content = mimeType.hasPrefix("audio/") || (videoCodec == nil && audioCodec != nil)
                ? .audioOnly
                : (audioCodec == nil && videoCodec != nil ? .videoOnly : .progressive)
            formats.append(YouTubeTVStreamFormat(
                id: entry["id"].string ?? "format-\(index)",
                url: url,
                content: content,
                mimeType: mimeType.isEmpty ? nil : mimeType,
                width: entry["width"].int,
                height: height,
                fps: fps,
                bitrate: entry["bitrate"].int,
                audioQuality: entry["audioQuality"].string,
                qualityLabel: qualityLabel(height: height, fps: fps) ?? entry["qualityLabel"].string
            ))
        }
        guard manifest != nil || !formats.isEmpty else {
            throw YouTubeTVError.streamsUnavailable
        }
        formats = formats.enumerated()
            .sorted { lhs, rhs in
                let left = (lhs.element.height ?? 0, lhs.element.bitrate ?? 0, lhs.offset)
                let right = (rhs.element.height ?? 0, rhs.element.bitrate ?? 0, rhs.offset)
                return left < right
            }
            .map(\.element)

        let seconds = max(180, output["ttlSeconds"].double ?? 900)
        let watchTracking = tracking(from: output)
        return YouTubeTVPlayback(
            videoID: output["videoId"].string ?? "",
            title: output["title"].string ?? "",
            channelID: nil,
            channelTitle: nil,
            durationSeconds: output["durationSeconds"].double,
            description: nil,
            isLive: false,
            hlsManifest: manifest,
            formats: formats,
            captions: output["captions"].array.compactMap { track in
                guard let url = track["url"].url, let languageCode = track["languageCode"].string else { return nil }
                return YouTubeTVCaptionTrack(
                    id: track["id"].string ?? languageCode,
                    languageCode: languageCode,
                    label: track["label"].string ?? languageCode,
                    url: url,
                    isAutoGenerated: track["isAutoGenerated"].bool ?? false
                )
            },
            chapters: output["chapters"].array.compactMap { chapter in
                guard let title = chapter["title"].string,
                      let start = chapter["startSeconds"].double,
                      let end = chapter["endSeconds"].double else { return nil }
                return YouTubeTVChapter(title: title, startSeconds: start, endSeconds: end, thumbnailURL: chapter["thumbnailURL"].url)
            },
            storyboardSpec: output["storyboardSpec"].string,
            requestHeaders: requestHeaders,
            expiresAt: now.addingTimeInterval(seconds),
            resolvedBy: resolvedBy,
            watchTracking: watchTracking,
            authorizedAccountID: nil
        )
    }

    private static func qualityLabel(height: Int?, fps: Double?) -> String? {
        guard let height else { return nil }
        if let fps, fps >= 48 {
            return "\(height)p\(Int(fps.rounded()))"
        }
        return "\(height)p"
    }

    /// An extension reports why it found no streams with a code and a message.
    private static func failure(code: String, message: String?) -> YouTubeTVError {
        switch code {
        case "age_restricted":
            return .playbackBlocked(.ageRestricted)
        case "geo_blocked":
            return .playbackBlocked(.regionBlocked)
        case "login_required":
            return .playbackBlocked(.requiresSignIn)
        case "unauthorized":
            return .requestFailed(statusCode: 401, message: message ?? "YouTube refused the sign-in.")
        case "unplayable":
            return .playbackBlocked(.unavailable)
        case "unavailable":
            return .playbackExtensionFailed(message ?? code)
        case "decoding_failed":
            return .invalidResponse
        default:
            return .streamsUnavailable
        }
    }
}
