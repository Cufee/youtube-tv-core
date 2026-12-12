import XCTest
@testable import YouTubeTVKit

final class PlaybackExtensionTests: XCTestCase {
    private let resolver = YouTubeTVPlaybackExtension(id: "test", name: "Test", version: "1.0.0")

    private func resolve(
        _ script: PlaybackExtensionScript,
        transport: any HTTPTransport,
        timeout: TimeInterval = 5
    ) async throws -> JSON {
        try await PlaybackExtensionRuntime.resolve(script, videoID: "v1", maxHeight: 2160, transport: transport, timeout: timeout)
    }

    // MARK: - Scripts

    func testReadsWhatAScriptDeclares() async {
        let script = extensionScript("fast-resolver", body: "return JSON.stringify({});")

        let metadata = await PlaybackExtensionRuntime.inspect(script.source)

        XCTAssertEqual(metadata, PlaybackExtensionRuntime.Metadata(id: "fast-resolver", name: "Test extension", version: "9.9.9"))
    }

    func testScriptWithoutAResolverIsNotAnExtension() async {
        let plain = "var somethingElse = 1;"
        let broken = "this is not javascript"

        let plainMetadata = await PlaybackExtensionRuntime.inspect(plain)
        let brokenMetadata = await PlaybackExtensionRuntime.inspect(broken)

        XCTAssertNil(plainMetadata)
        XCTAssertNil(brokenMetadata)
    }

    func testScriptReceivesTheVideoAndTheMaximumHeight() async throws {
        let world = World()
        let script = extensionScript("echo", body: "return JSON.stringify({ videoId: videoId, maxHeight: maxHeight });")

        let output = try await resolve(script, transport: world.transport)

        XCTAssertEqual(output["videoId"].string, "v1")
        XCTAssertEqual(output["maxHeight"].int, 2160)
        XCTAssertTrue(world.transport.requests.isEmpty, "A script that makes no request reaches no network")
    }

    func testScriptReachesTheNetworkOnlyThroughHostFetch() async throws {
        let world = World()
        world.transport.stub(path: "/data") { _ in Data("hello from the network".utf8) }
        let script = extensionScript("fetching", body: """
            var reply = JSON.parse(hostFetch(JSON.stringify({
              url: "https://api.test/data", method: "POST", timeoutSeconds: 5,
              headers: { "Authorization": "Bearer secret", "X-Test": "1" }, body: "asking"
            })));
            return JSON.stringify({ reply: reply });
            """)

        let output = try await resolve(script, transport: world.transport)

        XCTAssertEqual(output["reply"]["status"].int, 200)
        XCTAssertEqual(output["reply"]["body"].string, "hello from the network")
        XCTAssertNil(output["reply"]["error"].string)
        let request = try XCTUnwrap(world.transport.requests.first)
        XCTAssertEqual(request.httpMethod, "POST")
        XCTAssertEqual(request.httpBody, Data("asking".utf8))
        XCTAssertEqual(request.value(forHTTPHeaderField: "X-Test"), "1")
        XCTAssertEqual(request.timeoutInterval, 5)
        // A script never gets to use a sign-in, even if it asks for one.
        XCTAssertNil(request.value(forHTTPHeaderField: "Authorization"))
    }

    func testScriptCanOnlyReachHTTPOrALocalServer() async throws {
        let world = World()
        world.transport.stub("GET", path: "/fixture") { _ in Data("fixture".utf8) }
        let script = extensionScript("sandbox", body: """
            var blocked = JSON.parse(hostFetch(JSON.stringify({ url: "http://example.com/nope" })));
            var local = JSON.parse(hostFetch(JSON.stringify({ url: "http://localhost:8080/fixture" })));
            var failed = JSON.parse(hostFetch(JSON.stringify({ url: "not a url" })));
            return JSON.stringify({ blocked: blocked, local: local, failed: failed });
            """)

        let output = try await resolve(script, transport: world.transport)

        XCTAssertEqual(output["blocked"]["error"].string, "Blocked non-HTTPS URL")
        XCTAssertEqual(output["blocked"]["status"].int, 0)
        XCTAssertEqual(output["local"]["status"].int, 200)
        XCTAssertEqual(output["local"]["body"].string, "fixture")
        XCTAssertEqual(output["failed"]["error"].string, "Blocked non-HTTPS URL")
        XCTAssertEqual(world.transport.requests.map { $0.url?.host }, ["localhost"])
    }

    func testFailedRequestIsReportedToTheScript() async throws {
        let world = World()
        world.transport.stub("GET", path: "/missing", status: 404) { _ in Data("gone".utf8) }
        world.transport.stub("GET", path: "/broken") { _ in throw URLError(.notConnectedToInternet) }
        let script = extensionScript("failures", body: """
            var missing = JSON.parse(hostFetch(JSON.stringify({ url: "https://api.test/missing" })));
            var broken = JSON.parse(hostFetch(JSON.stringify({ url: "https://api.test/broken" })));
            return JSON.stringify({ missing: missing, broken: broken });
            """)

        let output = try await resolve(script, transport: world.transport)

        XCTAssertEqual(output["missing"]["status"].int, 404)
        XCTAssertEqual(output["missing"]["body"].string, "gone")
        XCTAssertEqual(output["broken"]["status"].int, 0)
        XCTAssertNotNil(output["broken"]["error"].string)
    }

    // MARK: - Failures

    func testScriptErrorsAreReported() async {
        let world = World()
        let thrown = extensionScript("throws", body: #"throw new Error("resolver exploded");"#)
        let noOutput = extensionScript("silent", body: "return undefined;")

        await assertFails(with: .playbackExtensionFailed("resolver exploded")) {
            _ = try await resolve(thrown, transport: world.transport)
        }
        await assertFails(with: .invalidResponse) {
            _ = try await resolve(noOutput, transport: world.transport)
        }
    }

    func testOutputThatIsNotJSONIsReported() async {
        let world = World()
        let script = extensionScript("prose", body: #"return "not json at all";"#)

        await assertFails(with: .invalidResponse) {
            _ = try await resolve(script, transport: world.transport)
        }
    }

    func testScriptThatNeverAnswersIsAbandoned() async {
        let world = World()
        let stuck = extensionScript("stuck", body: "while (true) {}")

        await assertFails(with: .playbackExtensionFailed("The playback extension did not answer within 0 seconds.")) {
            _ = try await resolve(stuck, transport: world.transport, timeout: 0.3)
        }
    }

    func testWaitingForAScriptCanBeCancelled() async throws {
        let script = extensionScript("waiting", body: """
            var reply = JSON.parse(hostFetch(JSON.stringify({ url: "https://api.test/slow", timeoutSeconds: 20 })));
            return JSON.stringify({ reply: reply });
            """)
        let task = Task {
            _ = try await PlaybackExtensionRuntime.resolve(script, videoID: "v1", maxHeight: 2160, transport: HangingTransport(), timeout: 60)
            return true
        }
        try await Task.sleep(for: .milliseconds(200))

        task.cancel()
        do {
            _ = try await task.value
            XCTFail("Expected cancellation")
        } catch is CancellationError {
            // Cancelling stopped the wait without waiting for the script's request.
        }
    }

    // MARK: - What an extension reports

    private func playback(from output: [String: Any]) async throws -> YouTubeTVPlayback {
        try await PlaybackExtensionOutput.playback(from: JSON(data: jsonData(output)), resolvedBy: resolver, now: Date(timeIntervalSince1970: 1_800_000_000))
    }

    func testReadsTheStreamsAnExtensionFound() async throws {
        let manifest = "https://manifest.example.invalid/master.m3u8"
        let playback = try await playback(from: [
            "videoId": "v1",
            "title": "A video",
            "durationSeconds": 321,
            "ttlSeconds": 100,
            "primaryFormat": [
                "id": "hls", "url": manifest, "mimeType": "application/x-mpegURL", "isHLS": true,
                "height": 2160, "fps": 60, "videoCodec": "vp09.00.51.08", "audioCodec": "mp4a.40.2",
                "headers": ["User-Agent": "Extension UA"],
            ],
            "alternateFormats": [
                ["url": manifest, "isHLS": true, "headers": ["User-Agent": "Extension UA"]],
                ["id": "140", "url": "https://stream.example.invalid/audio", "mimeType": "audio/mp4", "audioCodec": "mp4a.40.2", "headers": ["User-Agent": "Extension UA", "X-Extra": "1"]],
                ["id": "137", "url": "https://stream.example.invalid/video", "mimeType": "video/mp4", "videoCodec": "avc1.640028", "height": 1080, "headers": ["User-Agent": "Extension UA"]],
                ["id": "no-url", "mimeType": "video/mp4"],
            ],
            "captions": [["id": "en", "languageCode": "en", "label": "English", "url": "https://example.invalid/en.vtt"]],
            "chapters": [["title": "Intro", "startSeconds": 0, "endSeconds": 30], ["title": "Broken"]],
        ])

        XCTAssertEqual(playback.videoID, "v1")
        XCTAssertEqual(playback.title, "A video")
        XCTAssertEqual(playback.durationSeconds, 321)
        XCTAssertEqual(playback.hlsManifest, YouTubeTVHLSManifest(url: URL(string: manifest)!, maxHeight: 2160, maxFPS: 60))
        // The manifest is not among the streams, and the streams are ordered from the lowest to the highest quality.
        XCTAssertEqual(playback.formats.map(\.id), ["140", "137"])
        XCTAssertEqual(playback.formats.map(\.content), [.audioOnly, .videoOnly])
        XCTAssertEqual(playback.formats.last?.qualityLabel, "1080p")
        XCTAssertEqual(playback.requestHeaders, ["User-Agent": "Extension UA", "X-Extra": "1"])
        XCTAssertEqual(playback.captions.map(\.languageCode), ["en"])
        XCTAssertEqual(playback.chapters.map(\.title), ["Intro"])
        XCTAssertEqual(playback.expiresAt, Date(timeIntervalSince1970: 1_800_000_000).addingTimeInterval(180))
        XCTAssertEqual(playback.resolvedBy, resolver)
    }

    func testProgressiveStreamIsRecognisedWithoutCodecs() async throws {
        let playback = try await playback(from: [
            "primaryFormat": ["url": "https://stream.example.invalid/clip.m3u8"],
            "alternateFormats": [["url": "https://stream.example.invalid/one.m4a", "mimeType": "audio/mp4"]],
        ])

        XCTAssertEqual(playback.hlsManifest?.url.absoluteString, "https://stream.example.invalid/clip.m3u8")
        XCTAssertNil(playback.hlsManifest?.maxHeight)
        XCTAssertEqual(playback.formats.map(\.content), [.audioOnly])
    }

    func testReportsWhyAnExtensionFoundNoStreams() async {
        let cases: [([String: Any], YouTubeTVError)] = [
            (["error": ["code": "age_restricted", "message": "aged"]], .playbackBlocked(.ageRestricted)),
            (["error": ["code": "geo_blocked", "message": "geo"]], .playbackBlocked(.regionBlocked)),
            (["error": ["code": "login_required", "message": "bot"]], .playbackBlocked(.requiresSignIn)),
            (["error": ["code": "unplayable", "message": "This video is unavailable"]], .playbackBlocked(.unavailable)),
            (["error": ["code": "unavailable", "message": "YouTube player HTTP 500"]], .playbackExtensionFailed("YouTube player HTTP 500")),
            (["error": ["code": "decoding_failed", "message": "bad json"]], .invalidResponse),
            (["error": ["code": "format_unavailable", "message": "No HLS or progressive stream returned"]], .streamsUnavailable),
            (["primaryFormat": ["mimeType": "video/mp4"]], .streamsUnavailable),
        ]
        for (output, expected) in cases {
            await XCTAssertThrowsErrorAsync(try await playback(from: output)) { error in
                XCTAssertEqual(error as? YouTubeTVError, expected, "\(output)")
            }
        }
    }

    func testNothingToPlayIsReportedWhenTheScriptReportsNothing() async {
        await XCTAssertThrowsErrorAsync(try await playback(from: [String: Any]())) { error in
            XCTAssertEqual(error as? YouTubeTVError, .invalidResponse)
        }
    }

    // MARK: - The client

    func testTheClientTriesExtensionsInOrderUntilOneSucceeds() async throws {
        let world = World()
        let refusing = extensionScript("refusing", body: #"return JSON.stringify({ error: { code: "format_unavailable", message: "nothing" } });"#)
        let working = extensionScript("working", body: """
            return JSON.stringify({ primaryFormat: { url: "https://stream.example.invalid/live.m3u8", isHLS: true, height: 2160 } });
            """)

        let playback = try await world.clientWith(playbackExtensions: [refusing, working]).playback(videoID: "v1")

        XCTAssertEqual(playback.resolvedBy?.id, "working")
        XCTAssertEqual(playback.hlsManifest?.url.absoluteString, "https://stream.example.invalid/live.m3u8")
    }

    func testTheMostExplainingFailureIsReportedWhenEveryExtensionFails() async throws {
        let world = World()
        let unavailable = extensionScript("unavailable", body: #"return JSON.stringify({ error: { code: "format_unavailable", message: "nothing" } });"#)
        let refusing = extensionScript("refusing", body: #"return JSON.stringify({ error: { code: "login_required", message: "sign in" } });"#)

        await assertFails(with: .playbackBlocked(.requiresSignIn)) {
            _ = try await world.clientWith(playbackExtensions: [unavailable, refusing]).playback(videoID: "v1")
        }
        await assertFails(with: .playbackExtensionFailed("resolver exploded")) {
            _ = try await world.clientWith(playbackExtensions: [extensionScript("throws", body: #"throw new Error("resolver exploded");"#)]).playback(videoID: "v1")
        }
    }
}


private func XCTAssertThrowsErrorAsync<T>(
    _ expression: @autoclosure () async throws -> T,
    _ message: @autoclosure () -> String = "",
    file: StaticString = #filePath,
    line: UInt = #line,
    _ errorHandler: (Error) -> Void = { _ in }
) async {
    do {
        _ = try await expression()
        XCTFail(message(), file: file, line: line)
    } catch {
        errorHandler(error)
    }
}
