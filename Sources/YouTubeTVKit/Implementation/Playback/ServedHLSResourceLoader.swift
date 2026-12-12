import AVFoundation
import Foundation

/// AVFoundation's socket-free transport for generated HLS. The custom scheme is handled by the
/// player's resource loader, which serves playlists and forwards byte ranges to YouTube.
final class ServedHLSResourceLoader: NSObject, AVAssetResourceLoaderDelegate, @unchecked Sendable {
    private let queue = DispatchQueue(label: "YouTubeTVKit.served-hls")
    private let master: String
    private let playback: YouTubeTVPlayback
    private let transport: any HTTPTransport
    private let video: [YouTubeTVStreamFormat]
    private let audio: YouTubeTVStreamFormat?

    init(playback: YouTubeTVPlayback, transport: any HTTPTransport) throws {
        let playlist = try HLSPlaylistGenerator.master(for: playback)
        master = playlist.media["master.m3u8"] ?? ""
        self.playback = playback
        self.transport = transport
        video = playback.formats.filter { $0.content == .videoOnly }
        audio = playback.formats.filter { $0.content == .audioOnly && ($0.mimeType ?? "").hasPrefix("audio/mp4") }
            .max { ($0.bitrate ?? 0) < ($1.bitrate ?? 0) }
        super.init()
    }

    func resourceLoader(
        _ resourceLoader: AVAssetResourceLoader,
        shouldWaitForLoadingOfRequestedResource loadingRequest: AVAssetResourceLoadingRequest
    ) -> Bool {
        guard let url = loadingRequest.request.url else {
            loadingRequest.finishLoading(with: YouTubeTVError.invalidResponse)
            return true
        }
        let path = url.path
        if path == "/master.m3u8" {
            finish(loadingRequest, data: Data(master.utf8), mimeType: "application/vnd.apple.mpegurl")
            return true
        }
        if path.hasSuffix(".m3u8"), !path.hasPrefix("/stream/") {
            let name = String(path.dropFirst())
            guard let format = format(name: name),
                  let text = try? HLSPlaylistGenerator.mediaPlaylistText(
                    for: format,
                    duration: playback.durationSeconds ?? 0,
                    streamURL: URL(string: "yttv-hls://stream/\(name)")!
                  ) else {
                loadingRequest.finishLoading(with: YouTubeTVError.streamsUnavailable)
                return true
            }
            finish(loadingRequest, data: Data(text.utf8), mimeType: "application/vnd.apple.mpegurl")
            return true
        }
        guard path.hasPrefix("/stream/"), let format = format(name: String(path.dropFirst(8))) else {
            loadingRequest.finishLoading(with: YouTubeTVError.streamsUnavailable)
            return true
        }
        var request = URLRequest(url: format.url)
        request.httpMethod = "GET"
        for (name, value) in playback.requestHeaders { request.setValue(value, forHTTPHeaderField: name) }
        if let range = loadingRequest.request.allHTTPHeaderFields?["Range"] {
            request.setValue(range, forHTTPHeaderField: "Range")
        } else if let dataRequest = loadingRequest.dataRequest {
            let start = dataRequest.requestedOffset
            let end = dataRequest.requestsAllDataToEndOfResource || dataRequest.requestedLength == 0
                ? "" : String(start + Int64(dataRequest.requestedLength) - 1)
            request.setValue("bytes=\(start)-\(end)", forHTTPHeaderField: "Range")
        }
        Task {
            do {
                let response = try await transport.send(request)
                guard (200..<300).contains(response.statusCode) else {
                    loadingRequest.finishLoading(with: YouTubeTVError.requestFailed(
                        statusCode: response.statusCode, message: "The stream was refused."
                    ))
                    return
                }
                finish(loadingRequest, data: response.body, mimeType: format.mimeType)
            } catch {
                loadingRequest.finishLoading(with: error)
            }
        }
        return true
    }

    func makeAsset() -> AVURLAsset {
        let asset = AVURLAsset(url: URL(string: "yttv-hls://master.m3u8")!)
        asset.resourceLoader.setDelegate(self, queue: queue)
        return asset
    }

    private func format(name: String) -> YouTubeTVStreamFormat? {
        if name == "audio.m3u8" { return audio }
        return video.first { name == "video-\($0.id).m3u8" }
    }

    private func finish(_ request: AVAssetResourceLoadingRequest, data: Data, mimeType: String?) {
        if let info = request.contentInformationRequest {
            info.contentType = mimeType
            info.isByteRangeAccessSupported = true
            info.contentLength = Int64(data.count)
        }
        request.dataRequest?.respond(with: data)
        request.finishLoading()
    }
}
