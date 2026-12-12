import XCTest
@testable import YouTubeTVKit

final class MP4IndexTests: XCTestCase {
    // MARK: - Version 0

    func testVersion0SidxAfterAnotherBoxComputesAbsoluteRanges() throws {
        let sidx = makeSidx(
            version: 0,
            flags: 0x010203,
            referenceID: 1,
            timescale: 90_000,
            earliestPresentationTime: 1_800,
            firstOffset: 42,
            references: [
                (size: 1_000, duration: 180_000, type: 0, sap: true, sapType: 1),
                (size: 2_500, duration: 90_000, type: 0, sap: true, sapType: 1),
            ]
        )
        let leadingFree = makeBox("free", Data(repeating: 0, count: 4))
        let trailingFree = makeBox("free", Data(repeating: 0, count: 8))
        let data = leadingFree + sidx + trailingFree

        let parsed = try MP4Index.parse(data)
        XCTAssertEqual(parsed.version, 0)
        XCTAssertEqual(parsed.flags, 0x010203)
        XCTAssertEqual(parsed.referenceID, 1)
        XCTAssertEqual(parsed.timescale, 90_000)
        XCTAssertEqual(parsed.earliestPresentationTime, 1_800)
        XCTAssertEqual(parsed.firstOffset, 42)
        XCTAssertEqual(parsed.references.map(\.referencedSize), [1_000, 2_500])
        XCTAssertEqual(parsed.references.map(\.subsegmentDuration), [180_000, 90_000])
        XCTAssertEqual(parsed.references.map(\.startsWithSAP), [true, true])
        XCTAssertEqual(parsed.references.map(\.sapType), [1, 1])
        XCTAssertEqual(parsed.boxStart, leadingFree.count)
        XCTAssertEqual(parsed.boxEnd, leadingFree.count + sidx.count)
        XCTAssertEqual(parsed.duration, 3, accuracy: 0.000_001)

        let start = "1000-\(1000 + data.count - 1)"
        let fragments = try MP4Index.fragments(from: data, indexRange: start)
        let contentStart = 1_000 + leadingFree.count + sidx.count
        XCTAssertEqual(fragments, [
            .init(start: contentStart + 42, length: 1_000, duration: 2),
            .init(start: contentStart + 42 + 1_000, length: 2_500, duration: 1),
        ])
    }

    // MARK: - Version 1

    func testVersion1Reads64BitPresentationTimeAndFirstOffset() throws {
        let sidx = makeSidx(
            version: 1,
            flags: 0xABCDEF,
            referenceID: 2,
            timescale: 1_000,
            earliestPresentationTime: 0x1_0000_0002,
            firstOffset: 0x1_0000_0000,
            references: [
                (size: 123, duration: 2_000, type: 0, sap: true, sapType: 6),
            ]
        )

        let parsed = try MP4Index.parse(sidx)
        XCTAssertEqual(parsed.version, 1)
        XCTAssertEqual(parsed.earliestPresentationTime, 0x1_0000_0002)
        XCTAssertEqual(parsed.firstOffset, 0x1_0000_0000)

        let fragments = try MP4Index.fragments(
            from: parsed,
            contentStart: 10
        )
        XCTAssertEqual(fragments, [
            .init(start: 10 + 0x1_0000_0000, length: 123, duration: 2),
        ])
    }

    func testReferenceDurationsUseTheSidxTimescale() throws {
        let sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 60_000,
            earliestPresentationTime: 0,
            firstOffset: 0,
            references: [
                (size: 10, duration: 20_000, type: 0, sap: false, sapType: 0),
                (size: 20, duration: 30_000, type: 0, sap: false, sapType: 0),
            ]
        )

        let parsed = try MP4Index.parse(sidx)
        XCTAssertEqual(parsed.references[0].duration, 1.0 / 3.0, accuracy: 0.000_001)
        XCTAssertEqual(parsed.references[1].duration, 0.5, accuracy: 0.000_001)
        XCTAssertEqual(parsed.duration, 5.0 / 6.0, accuracy: 0.000_001)
    }

    // MARK: - Absolute ranges

    func testContentStartIsTheEndOfTheSidxNotTheWholeIndexRange() throws {
        let sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 1_000,
            earliestPresentationTime: 0,
            firstOffset: 5,
            references: [(size: 100, duration: 1_000, type: 0, sap: true, sapType: 1)]
        )
        let trailingBox = makeBox("free", Data(repeating: 0, count: 20))
        let data = sidx + trailingBox

        let fragments = try MP4Index.fragments(
            from: data,
            indexRange: "500-\(500 + data.count - 1)"
        )

        XCTAssertEqual(fragments, [
            .init(start: 500 + sidx.count + 5, length: 100, duration: 1),
        ])
    }

    func testExplicitContentStartIsUsedInsteadOfTheIndexRangeEnd() throws {
        let sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 1_000,
            earliestPresentationTime: 0,
            firstOffset: 10,
            references: [(size: 100, duration: 1_000, type: 0, sap: true, sapType: 1)]
        )

        let fragments = try MP4Index.fragments(
            from: sidx,
            indexRange: "100-\(100 + sidx.count - 1)",
            contentStart: 5_000
        )

        XCTAssertEqual(fragments, [
            .init(start: 5_010, length: 100, duration: 1),
        ])
    }

    func testContentLengthRejectsFragmentsPastTheStream() throws {
        let sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 1_000,
            earliestPresentationTime: 0,
            firstOffset: 0,
            references: [(size: 100, duration: 1_000, type: 0, sap: true, sapType: 1)]
        )

        XCTAssertThrowsError(
            try MP4Index.fragments(from: sidx, indexRange: "0-\(sidx.count - 1)", contentLength: sidx.count + 99)
        ) { error in
            XCTAssertEqual(error as? MP4Index.ParseError, .fragmentBeyondContent)
        }
    }

    // MARK: - Box walking and lengths

    func testLargeSizeBoxesAreSkippedBeforeTheSidx() throws {
        let sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 1_000,
            earliestPresentationTime: 0,
            firstOffset: 0,
            references: [(size: 10, duration: 1_000, type: 0, sap: true, sapType: 1)]
        )
        let skipped = makeLargeBox("free", Data(repeating: 0, count: 11))
        let data = skipped + sidx

        let parsed = try MP4Index.parse(data)
        XCTAssertEqual(parsed.boxStart, skipped.count)
        XCTAssertEqual(parsed.boxEnd, data.count)
    }

    func testBoxWithSizeZeroExtendsToTheEndOfTheData() throws {
        var sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 1_000,
            earliestPresentationTime: 0,
            firstOffset: 0,
            references: []
        )
        sidx.replaceSubrange(0..<4, with: Data([0, 0, 0, 0]))

        let parsed = try MP4Index.parse(sidx)
        XCTAssertEqual(parsed.boxEnd, sidx.count)
        XCTAssertTrue(parsed.references.isEmpty)
    }

    func testIndexRangeLengthMustMatchTheSuppliedBytes() {
        let sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 1_000,
            earliestPresentationTime: 0,
            firstOffset: 0,
            references: []
        )

        XCTAssertThrowsError(try MP4Index.fragments(from: sidx, indexRange: "0-\(sidx.count)")) { error in
            XCTAssertEqual(
                error as? MP4Index.ParseError,
                .indexLengthMismatch(expected: sidx.count + 1, actual: sidx.count)
            )
        }
    }

    func testTruncatedBoxIsRejected() {
        let sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 1_000,
            earliestPresentationTime: 0,
            firstOffset: 0,
            references: []
        )
        let truncated = sidx.dropLast()

        XCTAssertThrowsError(try MP4Index.parse(Data(truncated))) { error in
            XCTAssertEqual(error as? MP4Index.ParseError, .truncatedBox(offset: 0))
        }
    }

    func testMissingSidxIsRejected() {
        let data = makeBox("free", Data(repeating: 0, count: 4))

        XCTAssertThrowsError(try MP4Index.parse(data)) { error in
            XCTAssertEqual(error as? MP4Index.ParseError, .sidxNotFound)
        }
    }

    // MARK: - Malformed sidx fields

    func testUnsupportedVersionIsRejected() {
        let sidx = makeSidx(
            version: 2,
            flags: 0,
            referenceID: 1,
            timescale: 1_000,
            earliestPresentationTime: 0,
            firstOffset: 0,
            references: []
        )

        XCTAssertThrowsError(try MP4Index.parse(sidx)) { error in
            XCTAssertEqual(error as? MP4Index.ParseError, .unsupportedVersion(2))
        }
    }

    func testZeroTimescaleIsRejected() {
        let sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 0,
            earliestPresentationTime: 0,
            firstOffset: 0,
            references: []
        )

        XCTAssertThrowsError(try MP4Index.parse(sidx)) { error in
            XCTAssertEqual(error as? MP4Index.ParseError, .invalidTimescale)
        }
    }

    func testReferenceTableShorterThanReferenceCountIsRejected() {
        var sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 1_000,
            earliestPresentationTime: 0,
            firstOffset: 0,
            references: [(size: 10, duration: 1_000, type: 0, sap: true, sapType: 1)]
        )
        // The reference_count is the last two bytes of the fixed fields; claim two entries.
        let countOffset = sidx.count - 12 - 2
        sidx.replaceSubrange(countOffset..<(countOffset + 2), with: Data([0, 2]))

        XCTAssertThrowsError(try MP4Index.parse(sidx)) { error in
            XCTAssertEqual(error as? MP4Index.ParseError, .truncatedReferenceTable)
        }
    }

    func testHierarchicalSidxReferencesAreRejected() {
        let sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 1_000,
            earliestPresentationTime: 0,
            firstOffset: 0,
            references: [(size: 10, duration: 1_000, type: 1, sap: true, sapType: 1)]
        )

        XCTAssertThrowsError(try MP4Index.parse(sidx)) { error in
            XCTAssertEqual(error as? MP4Index.ParseError, .hierarchicalReference(index: 0))
        }
    }

    func testZeroSizedFragmentIsRejected() {
        let sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 1_000,
            earliestPresentationTime: 0,
            firstOffset: 0,
            references: [(size: 0, duration: 1_000, type: 0, sap: true, sapType: 1)]
        )

        XCTAssertThrowsError(try MP4Index.parse(sidx)) { error in
            XCTAssertEqual(error as? MP4Index.ParseError, .invalidReferenceSize(index: 0))
        }
    }

    func testMalformedIndexRangeIsRejected() {
        let sidx = makeSidx(
            version: 0,
            flags: 0,
            referenceID: 1,
            timescale: 1_000,
            earliestPresentationTime: 0,
            firstOffset: 0,
            references: []
        )

        XCTAssertThrowsError(try MP4Index.fragments(from: sidx, indexRange: "10")) { error in
            XCTAssertEqual(error as? MP4Index.ParseError, .invalidByteRange("10"))
        }
        XCTAssertThrowsError(try MP4Index.fragments(from: sidx, indexRange: "20-10")) { error in
            XCTAssertEqual(error as? MP4Index.ParseError, .invalidByteRange("20-10"))
        }
    }

    // MARK: - Playlist helper

    func testMediaPlaylistUsesFragmentRangesAndDurations() {
        let text = MP4Index.mediaPlaylistText(
            fragments: [
                .init(start: 1_201, length: 5_000, duration: 2.5),
                .init(start: 6_201, length: 7_000, duration: 3.25),
            ],
            initStart: 0,
            initLength: 701,
            streamURL: "https://stream.example.invalid/video.mp4"
        )

        XCTAssertEqual(text, """
        #EXTM3U
        #EXT-X-VERSION:7
        #EXT-X-TARGETDURATION:4
        #EXT-X-MEDIA-SEQUENCE:0
        #EXT-X-PLAYLIST-TYPE:VOD
        #EXT-X-MAP:URI="https://stream.example.invalid/video.mp4",BYTERANGE="701@0"
        #EXTINF:2.500,
        #EXT-X-BYTERANGE:5000@1201
        https://stream.example.invalid/video.mp4
        #EXTINF:3.250,
        #EXT-X-BYTERANGE:7000@6201
        https://stream.example.invalid/video.mp4
        #EXT-X-ENDLIST

        """)
    }

    // MARK: - Builders

    private func makeSidx(
        version: UInt8,
        flags: UInt32,
        referenceID: UInt32,
        timescale: UInt32,
        earliestPresentationTime: UInt64,
        firstOffset: UInt64,
        references: [(size: UInt32, duration: UInt32, type: UInt8, sap: Bool, sapType: UInt8)]
    ) -> Data {
        var payload = Data()
        payload.append(version)
        appendUInt24(flags, to: &payload)
        appendUInt32(referenceID, to: &payload)
        appendUInt32(timescale, to: &payload)
        if version == 0 {
            appendUInt32(UInt32(truncatingIfNeeded: earliestPresentationTime), to: &payload)
            appendUInt32(UInt32(truncatingIfNeeded: firstOffset), to: &payload)
        } else {
            appendUInt64(earliestPresentationTime, to: &payload)
            appendUInt64(firstOffset, to: &payload)
        }
        appendUInt16(0, to: &payload)
        appendUInt16(UInt16(references.count), to: &payload)
        for reference in references {
            appendUInt32((UInt32(reference.type) << 31) | reference.size, to: &payload)
            appendUInt32(reference.duration, to: &payload)
            let sapWord = (reference.sap ? UInt32(1) << 31 : 0)
                | (UInt32(reference.sapType & 0x7) << 28)
            appendUInt32(sapWord, to: &payload)
        }
        return makeBox("sidx", payload)
    }

    private func makeBox(_ type: String, _ payload: Data) -> Data {
        var data = Data()
        appendUInt32(UInt32(payload.count + 8), to: &data)
        data.append(type.data(using: .ascii)!)
        data.append(payload)
        return data
    }

    private func makeLargeBox(_ type: String, _ payload: Data) -> Data {
        var data = Data()
        appendUInt32(1, to: &data)
        data.append(type.data(using: .ascii)!)
        appendUInt64(UInt64(payload.count + 16), to: &data)
        data.append(payload)
        return data
    }

    private func appendUInt16(_ value: UInt16, to data: inout Data) {
        data.append(UInt8((value >> 8) & 0xFF))
        data.append(UInt8(value & 0xFF))
    }

    private func appendUInt24(_ value: UInt32, to data: inout Data) {
        data.append(UInt8((value >> 16) & 0xFF))
        data.append(UInt8((value >> 8) & 0xFF))
        data.append(UInt8(value & 0xFF))
    }

    private func appendUInt32(_ value: UInt32, to data: inout Data) {
        data.append(UInt8((value >> 24) & 0xFF))
        data.append(UInt8((value >> 16) & 0xFF))
        data.append(UInt8((value >> 8) & 0xFF))
        data.append(UInt8(value & 0xFF))
    }

    private func appendUInt64(_ value: UInt64, to data: inout Data) {
        appendUInt32(UInt32(value >> 32), to: &data)
        appendUInt32(UInt32(value & 0xFFFF_FFFF), to: &data)
    }
}
