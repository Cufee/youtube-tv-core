import XCTest
@testable import YouTubeTVKit

/// The shipped xcframework's C ABI, exercised without a network.
final class RustCoreTests: XCTestCase {
    private let player: [String: Any] = [
        "videoDetails": ["videoId": "v1", "lengthSeconds": "600"],
        "streamingData": [
            "formats": [],
            "adaptiveFormats": [[
                "itag": 137, "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                "url": "https://stream.example.invalid/video.mp4?n=challenge",
                "width": 1920, "height": 1080, "fps": 30, "bitrate": 5_000_000,
                "initRange": ["start": "0", "end": "700"],
                "indexRange": ["start": "701", "end": "1200"],
                "contentLength": "50000000",
            ], [
                "itag": 140, "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                "url": "https://stream.example.invalid/audio.mp4?n=challenge",
                "bitrate": 128_000,
                "initRange": ["start": "0", "end": "600"],
                "indexRange": ["start": "601", "end": "900"],
                "contentLength": "10000000",
            ]],
        ],
    ]

    func testParsesAPlayerAnswerAndBuildsAMaster() async throws {
        let parsed = try RustCore.object(from: try await RustCore.call([
            "type": "parse_player", "json": player,
        ]))
        XCTAssertEqual(parsed["video_id"].string, "v1")
        XCTAssertEqual(parsed["formats"].array.count, 2)

        let master = try RustCore.object(from: try await RustCore.call([
            "type": "hls_master", "playback": parsed.rawValue ?? [:],
        ]))
        XCTAssertTrue(try XCTUnwrap(master["master"].string).contains("RESOLUTION=1920x1080"))
        let video = try XCTUnwrap(master["media"].array.first { $0["name"].string == "video-137.m3u8" })
        XCTAssertTrue(try XCTUnwrap(video["content"].string).contains("BYTERANGE=\"701@0\""))
    }

    func testRefusesARequestItDoesNotKnow() async throws {
        do {
            _ = try RustCore.object(from: try await RustCore.call(["type": "not_a_request"]))
            XCTFail("The core accepted an unknown request")
        } catch let error as YouTubeTVError {
            guard case .requestFailed(let status, let message) = error else {
                return XCTFail("Unexpected error \(error)")
            }
            XCTAssertNil(status)
            XCTAssertTrue(message.contains("Unknown request type"))
        }
    }
}
