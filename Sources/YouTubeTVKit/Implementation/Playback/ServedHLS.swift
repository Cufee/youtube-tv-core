import Foundation

/// Serves the account's separate streams as HLS through a loopback origin. AVPlayer sends the
/// same HTTP requests it would send YouTube, so the account's user agent is not lost on a file URL.
final class ServedHLS {
    private let server: LoopbackHTTPServer
    let manifest: YouTubeTVHLSManifest

    init(playback: YouTubeTVPlayback, transport: any HTTPTransport, diagnostic: (@Sendable (String) -> Void)? = nil) throws {
        let playlist = try HLSPlaylistGenerator.master(for: playback)
        diagnostic?("loopback HLS created: \(playlist.media.count) playlists height=\(playlist.maxHeight)")
        let stateDiagnostic = diagnostic
        LoopbackHTTPServer.diagnostic = diagnostic
        let video = playback.formats.filter { $0.content == .videoOnly }
        let audio = playback.formats.filter { $0.content == .audioOnly }
        // The generator chooses the highest-bitrate MP4 audio; use that same stream in the proxy.
        let selectedAudio = audio.filter { ($0.mimeType ?? "").hasPrefix("audio/mp4") }.max { ($0.bitrate ?? 0) < ($1.bitrate ?? 0) } ?? audio.first
        let master = playlist.media["master.m3u8"] ?? ""
        let requestHeaders = playback.requestHeaders
        server = try LoopbackHTTPServer { path, headers in
            stateDiagnostic?("loopback request: \(path)")
            if path == "/master.m3u8" {
                return LoopbackHTTPResponse(
                    status: 200,
                    headers: ["Content-Type": "application/vnd.apple.mpegurl"],
                    body: Data(master.utf8)
                )
            }
            if path.hasSuffix(".m3u8"), !path.hasPrefix("/stream/") {
                let name = String(path.dropFirst())
                guard let format = name == "audio.m3u8" ? selectedAudio : video.first(where: { "video-\($0.id).m3u8" == name }),
                      let text = try? HLSPlaylistGenerator.mediaPlaylistText(
                        for: format, duration: playback.durationSeconds ?? 0,
                        streamURL: URL(string: "/stream/\(name)", relativeTo: URL(string: "http://127.0.0.1")!)!
                      ) else {
                    return LoopbackHTTPResponse(status: 404, headers: [:], body: Data())
                }
                return LoopbackHTTPResponse(
                    status: 200,
                    headers: ["Content-Type": "application/vnd.apple.mpegurl"],
                    body: Data(text.utf8)
                )
            }
            guard path.hasPrefix("/stream/"),
                  let format = path.hasSuffix("audio.m3u8") ? selectedAudio : video.first(where: { path.hasSuffix("video-\($0.id).m3u8") }) else {
                return LoopbackHTTPResponse(status: 404, headers: [:], body: Data())
            }
            var request = URLRequest(url: format.url)
            request.httpMethod = "GET"
            for (name, value) in requestHeaders { request.setValue(value, forHTTPHeaderField: name) }
            if let range = headers.first(where: { $0.key.caseInsensitiveCompare("Range") == .orderedSame })?.value {
                request.setValue(range, forHTTPHeaderField: "Range")
            }
            let semaphore = DispatchSemaphore(value: 0)
            let box = ResponseBox()
            Task {
                box.response = try? await transport.send(request)
                semaphore.signal()
            }
            _ = semaphore.wait(timeout: .now() + 25)
            guard let response = box.response else {
                return LoopbackHTTPResponse(status: 502, headers: [:], body: Data())
            }
            return LoopbackHTTPResponse(
                status: response.statusCode,
                headers: ["Content-Type": format.mimeType ?? "video/mp4"],
                body: response.body
            )
        }
        manifest = YouTubeTVHLSManifest(
            url: server.baseURL.appendingPathComponent("master.m3u8"),
            maxHeight: playlist.maxHeight,
            maxFPS: playlist.maxFPS
        )
    }
}


private final class ResponseBox: @unchecked Sendable {
    var response: HTTPResponse?
}
