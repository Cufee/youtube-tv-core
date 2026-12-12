import XCTest
import VideoToolbox
@testable import YouTubeTVKit

final class ServedHLSTests: XCTestCase {
    func testSeparate2160pStreamsAreServedAsHLSOverHTTP() async throws {
        let video = YouTubeTVStreamFormat(
            id: "401", url: URL(string: "https://stream.example.invalid/2160.mp4")!,
            content: .videoOnly, mimeType: "video/mp4; codecs=\"avc1.640028\"",
            width: 3840, height: 2160, bitrate: 12_000_000,
            initRange: "0-700", indexRange: "701-1200", contentLength: 50_000_000,
            codecs: "avc1.640028"
        )
        let audio = YouTubeTVStreamFormat(
            id: "140", url: URL(string: "https://stream.example.invalid/audio.mp4")!,
            content: .audioOnly, mimeType: "audio/mp4; codecs=\"mp4a.40.2\"",
            bitrate: 128_000, initRange: "0-600", indexRange: "601-900", contentLength: 10_000_000,
            codecs: "mp4a.40.2"
        )
        let playback = YouTubeTVPlayback(
            videoID: "v1", durationSeconds: 600, formats: [video, audio], expiresAt: Date()
        )
        let served = try ServedHLS(playback: playback, transport: StubTransport())
        defer { withExtendedLifetime(served) {} }
        XCTAssertEqual(served.manifest.maxHeight, 2160)
        let (data, response) = try await URLSession.shared.data(from: served.manifest.url)
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 200)
        let master = String(decoding: data, as: UTF8.self)
        XCTAssertTrue(master.contains("RESOLUTION=3840x2160"))
        XCTAssertTrue(master.contains("video-401.m3u8"))

        let mediaURL = served.manifest.url.deletingLastPathComponent().appendingPathComponent("video-401.m3u8")
        let (media, _) = try await URLSession.shared.data(from: mediaURL)
        let text = String(decoding: media, as: UTF8.self)
        XCTAssertTrue(text.contains("URI=\"http://127.0.0.1/stream/video-401.m3u8\""))
        XCTAssertTrue(text.contains("BYTERANGE=\"701@0\""))
    }
}
