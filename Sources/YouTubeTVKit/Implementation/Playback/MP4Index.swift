import Foundation

/// Reads the ISO BMFF segment index (`sidx`) YouTube puts in a stream's `indexRange`.
///
/// A `sidx` lists the fragments that follow it as byte sizes and durations. Turning those into
/// absolute ranges needs the position of the index in the stream: `first_offset` is measured from
/// the first byte after the `sidx` box, not from the start of the file.
enum MP4Index {
    /// One media fragment, as an absolute byte range in the stream and a duration in seconds.
    struct Fragment: Equatable, Sendable {
        let start: Int
        let length: Int
        let duration: Double
    }

    /// One entry in a `sidx` reference table.
    struct Reference: Equatable, Sendable {
        /// 0 for media, 1 for another `sidx`. Hierarchical indexes are not expanded here.
        let referenceType: UInt8
        let referencedSize: Int
        /// The duration in the `sidx` timescale.
        let subsegmentDuration: UInt32
        /// The duration in seconds.
        let duration: Double
        let startsWithSAP: Bool
        let sapType: UInt8
        let sapDeltaTime: UInt32
    }

    /// A parsed `sidx` box. `boxStart` and `boxEnd` are offsets in the supplied data.
    struct Index: Equatable, Sendable {
        let version: UInt8
        let flags: UInt32
        let referenceID: UInt32
        let timescale: UInt32
        let earliestPresentationTime: UInt64
        let firstOffset: UInt64
        let references: [Reference]
        let boxStart: Int
        let boxEnd: Int

        var duration: Double {
            references.reduce(0) { $0 + $1.duration }
        }
    }

    enum ParseError: Error, Equatable {
        case emptyData
        case invalidBoxHeader(offset: Int)
        case truncatedBox(offset: Int)
        case invalidBoxSize(offset: Int)
        case sidxNotFound
        case unsupportedVersion(UInt8)
        case truncatedSidx
        case invalidTimescale
        case truncatedReferenceTable
        case invalidReferenceSize(index: Int)
        case hierarchicalReference(index: Int)
        case invalidByteRange(String)
        case indexLengthMismatch(expected: Int, actual: Int)
        case invalidIndexStart(Int)
        case invalidContentStart(Int)
        case offsetOverflow
        case fragmentBeyondContent
    }

    /// Parses the first `sidx` box in `data`, skipping any other top-level boxes around it.
    ///
    /// The supplied bytes may be exactly the index range, or any buffer that begins at a box
    /// boundary and contains a `sidx`. A box with size `0` extends to the end of the buffer and a
    /// box with size `1` uses the following 64-bit `largesize`, as ISO BMFF requires.
    static func parse(_ data: Data) throws -> Index {
        let bytes = [UInt8](data)
        guard !bytes.isEmpty else { throw ParseError.emptyData }

        var offset = 0
        while offset < bytes.count {
            guard bytes.count - offset >= 8 else {
                throw ParseError.invalidBoxHeader(offset: offset)
            }

            let size32 = readUInt32(bytes, at: offset)
            let typeStart = offset + 4
            let type = String(decoding: bytes[typeStart..<(typeStart + 4)], as: UTF8.self)
            var headerSize = 8
            var boxSize: Int

            if size32 == 1 {
                guard bytes.count - offset >= 16 else {
                    throw ParseError.invalidBoxHeader(offset: offset)
                }
                let largeSize = readUInt64(bytes, at: offset + 8)
                guard largeSize <= UInt64(Int.max) else {
                    throw ParseError.invalidBoxSize(offset: offset)
                }
                boxSize = Int(largeSize)
                headerSize = 16
            } else if size32 == 0 {
                boxSize = bytes.count - offset
            } else {
                boxSize = Int(size32)
            }

            guard boxSize >= headerSize else {
                throw ParseError.invalidBoxSize(offset: offset)
            }
            guard boxSize <= bytes.count - offset else {
                throw ParseError.truncatedBox(offset: offset)
            }

            if type == "sidx" {
                return try parseSidxBox(
                    bytes,
                    boxStart: offset,
                    boxSize: boxSize,
                    headerSize: headerSize
                )
            }
            offset += boxSize
        }

        throw ParseError.sidxNotFound
    }

    /// Parses the index and computes absolute fragment ranges from the index's `indexRange`.
    ///
    /// `indexRange` is the inclusive `"start-end"` YouTube gives for the format. `data` must be
    /// exactly the bytes of that range. The first fragment starts at the end of the `sidx` box plus
    /// the box's `first_offset`; each later fragment follows the previous one's `referenced_size`.
    static func fragments(
        from data: Data,
        indexRange: String,
        contentLength: Int? = nil
    ) throws -> [Fragment] {
        let range = try validatedRange(indexRange, dataLength: data.count)
        let parsed = try parse(data)
        let (contentStart, overflow) = range.start.addingReportingOverflow(parsed.boxEnd)
        guard !overflow else { throw ParseError.offsetOverflow }
        return try fragments(from: parsed, contentStart: contentStart, contentLength: contentLength)
    }

    /// Parses the index and computes ranges with an explicit absolute stream position for the
    /// first byte after the `sidx` box.
    static func fragments(
        from data: Data,
        indexRange: String,
        contentStart: Int,
        contentLength: Int? = nil
    ) throws -> [Fragment] {
        _ = try validatedRange(indexRange, dataLength: data.count)
        let parsed = try parse(data)
        return try fragments(from: parsed, contentStart: contentStart, contentLength: contentLength)
    }

    /// A convenience form when the byte range is already split into its inclusive endpoints.
    static func fragments(
        from data: Data,
        indexStart: Int,
        indexEnd: Int,
        contentLength: Int? = nil
    ) throws -> [Fragment] {
        try fragments(from: data, indexRange: "\(indexStart)-\(indexEnd)", contentLength: contentLength)
    }

    /// Computes absolute ranges from a parsed index whose box is followed by `contentStart`.
    ///
    /// Pass the absolute stream offset of the first byte after the `sidx` box. For an index range
    /// containing only the `sidx`, this is `indexEnd + 1`; if the buffer has trailing boxes, use
    /// the end of the `sidx` box instead, which is what the range-aware overload does.
    static func fragments(
        from index: Index,
        contentStart: Int,
        contentLength: Int? = nil
    ) throws -> [Fragment] {
        guard contentStart >= 0 else { throw ParseError.invalidContentStart(contentStart) }
        guard index.firstOffset <= UInt64(Int.max) else { throw ParseError.offsetOverflow }
        guard contentStart <= Int.max - Int(index.firstOffset) else {
            throw ParseError.offsetOverflow
        }

        var cursor = contentStart + Int(index.firstOffset)
        if let contentLength, cursor > contentLength {
            throw ParseError.fragmentBeyondContent
        }

        var fragments: [Fragment] = []
        fragments.reserveCapacity(index.references.count)
        for (position, reference) in index.references.enumerated() {
            guard reference.referencedSize > 0 else {
                throw ParseError.invalidReferenceSize(index: position)
            }
            let result = cursor.addingReportingOverflow(reference.referencedSize)
            guard !result.overflow else { throw ParseError.offsetOverflow }
            let end = result.partialValue
            if let contentLength, end > contentLength {
                throw ParseError.fragmentBeyondContent
            }
            fragments.append(Fragment(
                start: cursor,
                length: reference.referencedSize,
                duration: reference.duration
            ))
            cursor = end
        }
        return fragments
    }

    /// Builds a VOD media playlist that refers to the stream's fragments by byte range.
    ///
    /// The initialization range and stream address are the caller's, so this can be used with the
    /// existing HLS generator without making that generator responsible for `sidx` parsing.
    static func mediaPlaylistText(
        fragments: [Fragment],
        initStart: Int,
        initLength: Int,
        streamURL: String,
        version: Int = 7
    ) -> String {
        let target = max(1, Int((fragments.map(\.duration).max() ?? 0).rounded(.up)))
        var text = """
        #EXTM3U
        #EXT-X-VERSION:\(version)
        #EXT-X-TARGETDURATION:\(target)
        #EXT-X-MEDIA-SEQUENCE:0
        #EXT-X-PLAYLIST-TYPE:VOD
        #EXT-X-MAP:URI="\(streamURL)",BYTERANGE="\(initLength)@\(initStart)"
        """
        for fragment in fragments {
            let seconds = String(
                format: "%.3f",
                locale: Locale(identifier: "en_US_POSIX"),
                fragment.duration
            )
            text += "\n#EXTINF:\(seconds),"
            text += "\n#EXT-X-BYTERANGE:\(fragment.length)@\(fragment.start)"
            text += "\n\(streamURL)"
        }
        text += "\n#EXT-X-ENDLIST\n"
        return text
    }

    // MARK: - Box parsing

    private static func parseSidxBox(
        _ bytes: [UInt8],
        boxStart: Int,
        boxSize: Int,
        headerSize: Int
    ) throws -> Index {
        let payloadStart = boxStart + headerSize
        let payloadEnd = boxStart + boxSize
        guard payloadStart <= payloadEnd, payloadEnd - payloadStart >= 4 else {
            throw ParseError.truncatedSidx
        }

        let version = bytes[payloadStart]
        let flags = readUInt24(bytes, at: payloadStart + 1)
        guard version == 0 || version == 1 else {
            throw ParseError.unsupportedVersion(version)
        }

        var cursor = payloadStart + 4
        guard cursor + 8 <= payloadEnd else { throw ParseError.truncatedSidx }
        let referenceID = readUInt32(bytes, at: cursor)
        cursor += 4
        let timescale = readUInt32(bytes, at: cursor)
        cursor += 4
        guard timescale > 0 else { throw ParseError.invalidTimescale }

        let earliestPresentationTime: UInt64
        let firstOffset: UInt64
        if version == 0 {
            guard cursor + 8 <= payloadEnd else { throw ParseError.truncatedSidx }
            earliestPresentationTime = UInt64(readUInt32(bytes, at: cursor))
            cursor += 4
            firstOffset = UInt64(readUInt32(bytes, at: cursor))
            cursor += 4
        } else {
            guard cursor + 16 <= payloadEnd else { throw ParseError.truncatedSidx }
            earliestPresentationTime = readUInt64(bytes, at: cursor)
            cursor += 8
            firstOffset = readUInt64(bytes, at: cursor)
            cursor += 8
        }

        guard cursor + 4 <= payloadEnd else { throw ParseError.truncatedSidx }
        cursor += 2 // reserved
        let referenceCount = Int(readUInt16(bytes, at: cursor))
        cursor += 2

        guard referenceCount <= (payloadEnd - cursor) / 12 else {
            throw ParseError.truncatedReferenceTable
        }

        var references: [Reference] = []
        references.reserveCapacity(referenceCount)
        for index in 0..<referenceCount {
            guard cursor + 12 <= payloadEnd else {
                throw ParseError.truncatedReferenceTable
            }
            let sizeWord = readUInt32(bytes, at: cursor)
            let referenceType = UInt8(sizeWord >> 31)
            let referencedSize = Int(sizeWord & 0x7FFF_FFFF)
            let subsegmentDuration = readUInt32(bytes, at: cursor + 4)
            let sapWord = readUInt32(bytes, at: cursor + 8)
            cursor += 12

            guard referenceType == 0 else {
                throw ParseError.hierarchicalReference(index: index)
            }
            guard referencedSize > 0 else {
                throw ParseError.invalidReferenceSize(index: index)
            }

            references.append(Reference(
                referenceType: referenceType,
                referencedSize: referencedSize,
                subsegmentDuration: subsegmentDuration,
                duration: Double(subsegmentDuration) / Double(timescale),
                startsWithSAP: (sapWord >> 31) != 0,
                sapType: UInt8((sapWord >> 28) & 0x7),
                sapDeltaTime: sapWord & 0x0FFF_FFFF
            ))
        }

        return Index(
            version: version,
            flags: flags,
            referenceID: referenceID,
            timescale: timescale,
            earliestPresentationTime: earliestPresentationTime,
            firstOffset: firstOffset,
            references: references,
            boxStart: boxStart,
            boxEnd: payloadEnd
        )
    }

    private static func validatedRange(
        _ text: String,
        dataLength: Int
    ) throws -> (start: Int, end: Int) {
        let range = try byteRange(text)
        // `end - start` cannot overflow because both values are nonnegative and end >= start.
        let distance = range.end - range.start
        guard distance < Int.max else { throw ParseError.offsetOverflow }
        let expectedLength = distance + 1
        guard expectedLength == dataLength else {
            throw ParseError.indexLengthMismatch(expected: expectedLength, actual: dataLength)
        }
        return range
    }

    private static func byteRange(_ text: String) throws -> (start: Int, end: Int) {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let parts = text.split(separator: "-", omittingEmptySubsequences: false)
        guard parts.count == 2,
              let start = Int(parts[0]),
              let end = Int(parts[1]),
              start >= 0,
              end >= start else {
            throw ParseError.invalidByteRange(text)
        }
        return (start, end)
    }

    private static func readUInt16(_ bytes: [UInt8], at offset: Int) -> UInt16 {
        (UInt16(bytes[offset]) << 8) | UInt16(bytes[offset + 1])
    }

    private static func readUInt24(_ bytes: [UInt8], at offset: Int) -> UInt32 {
        (UInt32(bytes[offset]) << 16)
            | (UInt32(bytes[offset + 1]) << 8)
            | UInt32(bytes[offset + 2])
    }

    private static func readUInt32(_ bytes: [UInt8], at offset: Int) -> UInt32 {
        (UInt32(bytes[offset]) << 24)
            | (UInt32(bytes[offset + 1]) << 16)
            | (UInt32(bytes[offset + 2]) << 8)
            | UInt32(bytes[offset + 3])
    }

    private static func readUInt64(_ bytes: [UInt8], at offset: Int) -> UInt64 {
        (UInt64(readUInt32(bytes, at: offset)) << 32)
            | UInt64(readUInt32(bytes, at: offset + 4))
    }
}
