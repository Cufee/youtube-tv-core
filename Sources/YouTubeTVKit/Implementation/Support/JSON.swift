import Foundation

/// A JSON value with forgiving access: a missing key or index yields a null value instead of failing.
struct JSON {
    private let raw: Any?

    init(_ raw: Any?) {
        self.raw = raw
    }

    init(data: Data) {
        raw = try? JSONSerialization.jsonObject(with: data, options: [.fragmentsAllowed])
    }

    var isNull: Bool {
        raw == nil || raw is NSNull
    }

    /// The value as `JSONSerialization` produced it, for a host that forwards it unchanged.
    var rawValue: Any? { raw }

    subscript(key: String) -> JSON {
        JSON((raw as? [String: Any])?[key])
    }

    subscript(index: Int) -> JSON {
        guard let items = raw as? [Any], items.indices.contains(index) else { return JSON(nil) }
        return JSON(items[index])
    }

    var array: [JSON] {
        (raw as? [Any])?.map { JSON($0) } ?? []
    }

    var keys: [String] {
        (raw as? [String: Any])?.keys.sorted() ?? []
    }

    /// The members of an object. Empty for anything else.
    var object: [String: JSON] {
        (raw as? [String: Any])?.mapValues { JSON($0) } ?? [:]
    }

    var hasObjectValue: Bool {
        raw is [String: Any]
    }

    var isArray: Bool {
        (raw as? [Any]) != nil
    }

    func hasKey(_ key: String) -> Bool {
        (raw as? [String: Any])?[key] != nil
    }

    var string: String? {
        raw as? String
    }

    /// Numbers arrive as numbers or, in some responses, as numeric strings.
    var double: Double? {
        if let number = raw as? NSNumber { return number.doubleValue }
        return (raw as? String).flatMap { Double($0) }
    }

    var int: Int? {
        if let number = raw as? NSNumber { return number.intValue }
        return (raw as? String).flatMap { Int($0) }
    }

    var bool: Bool? {
        raw as? Bool
    }

    var url: URL? {
        string.flatMap(URL.init(string:))
    }

    /// Text of a YouTube text node, which is either `simpleText` or `runs`.
    var text: String? {
        if let simple = self["simpleText"].string { return simple }
        let runs = self["runs"].array.compactMap { $0["text"].string }
        return runs.isEmpty ? nil : runs.joined()
    }

    /// Every value stored under `key` anywhere below, in document order.
    func descendants(ofKey key: String) -> [JSON] {
        var found: [JSON] = []
        collect(key, into: &found)
        return found
    }

    private func collect(_ key: String, into found: inout [JSON]) {
        if let object = raw as? [String: Any] {
            if let value = object[key] { found.append(JSON(value)) }
            for name in object.keys.sorted() {
                JSON(object[name]).collect(key, into: &found)
            }
        } else if let items = raw as? [Any] {
            for item in items {
                JSON(item).collect(key, into: &found)
            }
        }
    }
}

/// Parses values out of YouTube's JSON the same way everywhere.
enum ValueParser {
    /// Seconds in a duration such as `"1:25:13"`, `"12:05"` or `"0:41"`.
    static func durationSeconds(_ text: String?) -> Double? {
        guard let text else { return nil }
        let parts = text.split(separator: ":").compactMap { Double($0) }
        guard parts.count == 2 || parts.count == 3, parts.allSatisfy({ $0 >= 0 }) else { return nil }
        return parts.reduce(0) { $0 * 60 + $1 }
    }

    /// Count in a label such as `"12 videos"` or `"1.2K videos"`.
    static func count(_ text: String?) -> Int? {
        guard let text else { return nil }
        var number = ""
        var multiplier = 1.0
        for character in text {
            if character.isNumber || character == "." {
                number.append(character)
            } else if character.isLetter {
                switch character.lowercased() {
                case "k": multiplier = 1_000
                case "m": multiplier = 1_000_000
                case "b": multiplier = 1_000_000_000
                default: return nil
                }
                break
            } else if !number.isEmpty {
                break
            }
        }
        guard let value = Double(number), value >= 0 else { return nil }
        return Int((value * multiplier).rounded())
    }

    /// URL of the largest thumbnail in a `thumbnails` array.
    static func thumbnailURL(in thumbnails: JSON) -> URL? {
        thumbnails.array
            .compactMap { entry -> (URL, Int)? in
                guard let url = entry["url"].url else { return nil }
                return (url, (entry["width"].int ?? 0) * (entry["height"].int ?? 0))
            }
            .max { $0.1 < $1.1 }?.0
    }

    static func thumbnailURL(inContainer container: JSON) -> URL? {
        thumbnailURL(in: container["thumbnails"])
    }
}
