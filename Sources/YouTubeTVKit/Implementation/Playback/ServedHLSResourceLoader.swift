import AVFoundation
import Foundation
import UniformTypeIdentifiers
import VideoToolbox

/// AVFoundation's socket-free transport for generated HLS. The custom scheme is handled by the
/// player's resource loader, which serves playlists and forwards byte ranges to YouTube.
final class ServedHLSResourceLoader: NSObject, AVAssetResourceLoaderDelegate, @unchecked Sendable {
    private let queue = DispatchQueue(label: "YouTubeTVKit.served-hls")
    private let master: String
    let manifest: YouTubeTVHLSManifest
    private let playback: YouTubeTVPlayback
    private let transport: any HTTPTransport
    private let video: [YouTubeTVStreamFormat]
    private let audio: [YouTubeTVStreamFormat]

    init(playback: YouTubeTVPlayback, transport: any HTTPTransport, diagnostic: (@Sendable (String) -> Void)? = nil) throws {
        let playlist = try HLSPlaylistGenerator.master(for: playback)
        master = playlist.media["master.m3u8"] ?? ""
        manifest = YouTubeTVHLSManifest(url: URL(string: "yttv-hls://local/master.m3u8")!, maxHeight: playlist.maxHeight, maxFPS: playlist.maxFPS)
        let fourK = playback.formats.filter { ($0.height ?? 0) >= 2160 }
        diagnostic?("AV1 hardware decode: \(VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1))")
        diagnostic?("4K formats: \(fourK.map { "\($0.id):\($0.codecs ?? "unknown")" }.joined(separator: " | "))")
        diagnostic?("HLS master: \(master.replacingOccurrences(of: "\n", with: " ; "))")
        self.playback = playback
        self.transport = transport
        video = playback.formats.filter { $0.content == .videoOnly }
        audio = playback.formats.filter { $0.content == .audioOnly && ($0.mimeType ?? "").hasPrefix("audio/mp4") }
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
            guard let format = format(name: name) else {
                loadingRequest.finishLoading(with: YouTubeTVError.streamsUnavailable)
                return true
            }
            Task {
                do {
                    let text = try await mediaPlaylist(for: format, name: name)
                    finish(loadingRequest, data: Data(text.utf8), mimeType: "application/vnd.apple.mpegurl")
                } catch {
                    loadingRequest.finishLoading(with: error)
                }
            }
            return true
        }
        guard path.hasPrefix("/stream/"), let format = format(name: String(path.dropFirst(8))) else {
            loadingRequest.finishLoading(with: YouTubeTVError.streamsUnavailable)
            return true
        }
        // AVFoundation's HLS engine needs to issue its own byte-range requests to the media
        // origin. Supplying proxied segment bytes here is rejected by CoreMedia.
        var redirected = URLRequest(url: format.url)
        redirected.httpMethod = "GET"
        for (name, value) in playback.requestHeaders {
            redirected.setValue(value, forHTTPHeaderField: name)
        }
        loadingRequest.redirect = redirected
        loadingRequest.response = HTTPURLResponse(
            url: url,
            statusCode: 302,
            httpVersion: "HTTP/1.1",
            headerFields: ["Location": format.url.absoluteString]
        )
        loadingRequest.finishLoading()
        return true
    }

    private func mediaPlaylist(for format: YouTubeTVStreamFormat, name: String) async throws -> String {
        guard let indexRange = format.indexRange, let contentLength = format.contentLength else {
            throw YouTubeTVError.streamsUnavailable
        }
        var request = URLRequest(url: format.url)
        request.setValue("bytes=\(indexRange)", forHTTPHeaderField: "Range")
        for (key, value) in playback.requestHeaders { request.setValue(value, forHTTPHeaderField: key) }
        let response = try await transport.send(request)
        guard (200..<300).contains(response.statusCode) else { throw YouTubeTVError.streamsUnavailable }
        let fragments = try MP4Index.fragments(from: response.body, indexRange: indexRange, contentLength: contentLength)
        let initParts = format.initRange?.split(separator: "-") ?? []
        let initStart = Int(initParts.first ?? "") ?? 0
        let initEnd = Int(initParts.last ?? "") ?? 0
        return MP4Index.mediaPlaylistText(
            fragments: fragments,
            initStart: initStart,
            initLength: initEnd - initStart + 1,
            streamURL: "yttv-hls://local/stream/\(name)"
        )
    }

    func makeAsset() -> AVURLAsset {
        let asset = AVURLAsset(url: URL(string: "yttv-hls://local/master.m3u8")!, options: [
            AVURLAssetHTTPUserAgentKey: playback.requestHeaders["User-Agent"] ?? HTTP.tvUserAgent,
            "AVURLAssetHTTPHeaderFieldsKey": playback.requestHeaders,
        ])
        asset.resourceLoader.setDelegate(self, queue: queue)
        return asset
    }

    private func format(name: String) -> YouTubeTVStreamFormat? {
        if name.hasPrefix("audio-"), let track = audio.first(where: { name == "audio-\($0.id).m3u8" }) { return track }
        return video.first { name == "video-\($0.id).m3u8" }
    }

    private func finish(_ request: AVAssetResourceLoadingRequest, data: Data, mimeType: String?) {
        if let info = request.contentInformationRequest {
            info.contentType = UTType(mimeType: mimeType ?? "")?.identifier ?? "public.m3u-playlist"
            info.isByteRangeAccessSupported = false
            info.contentLength = Int64(data.count)
        }
        request.dataRequest?.respond(with: data)
        request.finishLoading()
    }
}
