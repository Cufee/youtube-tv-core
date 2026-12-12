import Foundation
import VideoToolbox

/// Builds an HLS master playlist from the separate video and audio streams YouTube gives the TV
/// client, so a player that plays one address can still play the full range of qualities.
enum HLSPlaylistGenerator {
    struct Playlist {
        let url: URL
        let maxHeight: Int
        let maxFPS: Double
        /// Relative media playlist names and their contents, for a host's loopback HTTP server.
        let media: [String: String]
    }

    static func master(for playback: YouTubeTVPlayback) throws -> Playlist {
        guard !playback.isLive else { throw YouTubeTVError.streamsUnavailable }
        let av1Supported = VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1)
        let videoFormats = playback.formats.filter { format in
            format.content == .videoOnly
                && (format.mimeType ?? "").hasPrefix("video/mp4")
                && Self.isPlayable(format)
                && format.initRange != nil
                && format.indexRange != nil
                && format.contentLength != nil
        }.sorted { lhs, rhs in
            (lhs.height ?? 0, lhs.fps ?? 0) < (rhs.height ?? 0, rhs.fps ?? 0)
        }
        // One entry per distinct audio track, not just the highest-bitrate track. Language and
        // originality are what lets AVPlayer follow the viewer and lets the host offer a switch.
        let audioFormats = playback.formats.filter { format in
            format.content == .audioOnly
                && (format.mimeType ?? "").hasPrefix("audio/mp4")
                && format.initRange != nil
                && format.indexRange != nil
                && format.contentLength != nil
        }
        guard !videoFormats.isEmpty, let fallbackAudio = audioFormats.max(by: { ($0.bitrate ?? 0) < ($1.bitrate ?? 0) }) else {
            throw YouTubeTVError.streamsUnavailable
        }
        let preferredLanguages = Locale.preferredLanguages.map { $0.lowercased() }
        func languageRank(_ format: YouTubeTVStreamFormat) -> Int {
            guard let language = format.audioTrack?.languageCode?.lowercased() else { return preferredLanguages.count + 1 }
            return preferredLanguages.firstIndex(where: { $0 == language || $0.hasPrefix(language + "-") || language.hasPrefix($0 + "-") })
                ?? preferredLanguages.count
        }
        let defaultAudio = audioFormats.min {
            (languageRank($0), $0.audioTrack?.isOriginal == true ? 0 : 1, -($0.bitrate ?? 0))
                < (languageRank($1), $1.audioTrack?.isOriginal == true ? 0 : 1, -($1.bitrate ?? 0))
        } ?? fallbackAudio

        let duration = playback.durationSeconds ?? 0
        var media: [String: String] = [:]
        var master = "#EXTM3U\n#EXT-X-VERSION:7\n"
        for audio in audioFormats {
            let name = "audio-\(audio.id).m3u8"
            media[name] = try mediaPlaylistText(for: audio, duration: duration)
            let language = audio.audioTrack?.languageCode ?? "und"
            let title = (audio.audioTrack?.displayName ?? language).replacingOccurrences(of: "\"", with: "'")
            let isDefault = audio.id == defaultAudio.id ? "YES" : "NO"
            master += "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"\(title)\",LANGUAGE=\"\(language)\",DEFAULT=\(isDefault),AUTOSELECT=YES,URI=\"\(name)\"\n"
        }
        for video in videoFormats {
            let name = "video-\(video.id).m3u8"
            media[name] = try mediaPlaylistText(for: video, duration: duration)
            let codecs = [video.codecs, defaultAudio.codecs].compactMap { $0 }.joined(separator: ",")
            let bandwidth = max(1, (video.bitrate ?? 0) + (defaultAudio.bitrate ?? 0))
            master += "\n#EXT-X-STREAM-INF:BANDWIDTH=\(bandwidth),"
            master += "RESOLUTION=\(video.width ?? 0)x\(video.height ?? 0),"
            master += "CODECS=\"\(codecs)\",AUDIO=\"audio\"\n\(name)"
        }
        let best = videoFormats.last
        return Playlist(url: URL(string: "yttv-hls://local/master.m3u8")!, maxHeight: best?.height ?? 0, maxFPS: best?.fps ?? 0,
                        media: media.merging(["master.m3u8": master]) { _, new in new })
    }

    /// AVPlayer starts H.264 and HEVC at once; AV1 only where the device decodes it. VP9 is left
    /// out: YouTube serves it as WebM, which HLS byte ranges cannot describe.
    private static func isPlayable(_ format: YouTubeTVStreamFormat) -> Bool {
        guard let codecs = format.codecs else { return false }
        if codecs.hasPrefix("avc1") || codecs.hasPrefix("hvc1") || codecs.hasPrefix("hev1") {
            return true
        }
        if codecs.hasPrefix("av01") {
            return VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1)
        }
        return false
    }

    /// One segment, the whole stream after its index, as HLS byte ranges of the same address.
    private static func mediaPlaylist(
        for format: YouTubeTVStreamFormat,
        in directory: URL,
        name: String,
        duration: Double
    ) throws -> URL {
        let playlist = try mediaPlaylistText(for: format, duration: duration)
        let url = directory.appendingPathComponent(name)
        try playlist.write(to: url, atomically: true, encoding: .utf8)
        return url
    }

    static func mediaPlaylistText(
        for format: YouTubeTVStreamFormat,
        duration: Double,
        streamURL: URL? = nil
    ) throws -> String {
        guard let initRange = format.initRange,
              let indexRange = format.indexRange,
              let contentLength = format.contentLength else {
            throw YouTubeTVError.streamsUnavailable
        }
        let initParts = initRange.split(separator: "-")
        let initStart = Int(initParts.first ?? "") ?? 0
        let initEnd = Int(initParts.last ?? "") ?? 0
        let initLength = max(0, initEnd - initStart + 1)
        let indexEnd = Int(indexRange.split(separator: "-").last ?? "") ?? 0
        let mediaStart = indexEnd + 1
        let mediaLength = max(0, contentLength - mediaStart)
        let target = max(1, Int(duration.rounded(.up)))
        let seconds = String(format: "%.3f", locale: Locale(identifier: "en_US_POSIX"), duration)
        let address = (streamURL ?? format.url).absoluteString
        let playlist = """
        #EXTM3U
        #EXT-X-VERSION:7
        #EXT-X-TARGETDURATION:\(target)
        #EXT-X-MEDIA-SEQUENCE:0
        #EXT-X-PLAYLIST-TYPE:VOD
        #EXT-X-MAP:URI="\(address)",BYTERANGE="\(initLength)@\(initStart)"
        #EXTINF:\(seconds),
        #EXT-X-BYTERANGE:\(mediaLength)@\(mediaStart)
        \(address)
        #EXT-X-ENDLIST
        """
        return playlist
    }
}
