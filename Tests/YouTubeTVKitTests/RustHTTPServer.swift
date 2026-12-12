import Foundation
import YouTubeTVKit

/// A loopback HTTP server with a file of the requests Rust actually sent.
final class RustHTTPServer: @unchecked Sendable {
    private let process: Process
    private let directory: URL
    let port: UInt16

    init(answers: [Int]) throws {
        directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let records = directory.appendingPathComponent("requests.jsonl")
        FileManager.default.createFile(atPath: records.path, contents: nil)
        let answer = [
            "playabilityStatus": ["status": "OK"],
            "videoDetails": ["videoId": "v1", "lengthSeconds": "600"],
            "streamingData": [
                "hlsManifestUrl": "https://manifest.example.invalid/live.m3u8?n=challenge",
                "formats": [[
                    "itag": 18, "url": "https://stream.example.invalid/360.mp4",
                    "mimeType": "video/mp4", "height": 360,
                ]],
            ],
            "playbackTracking": ["videostatsWatchtimeUrl": ["baseUrl": "https://s.youtube.com/api/stats/watchtime?ei=e&vm=v&of=o"]],
        ]
        let script = #"""
        import socket, json, sys
        records, answers, answer = sys.argv[1], json.loads(sys.argv[2]), json.loads(sys.argv[3])
        def record(value):
            with open(records, 'a') as file:
                file.write(json.dumps(value) + '\n')
        s = socket.socket()
        s.bind(('127.0.0.1', 0))
        s.listen()
        print(s.getsockname()[1], flush=True)
        for status in answers:
            connection, _ = s.accept()
            request = b''
            while b'\r\n\r\n' not in request:
                request += connection.recv(16384)
            head, _, body = request.partition(b'\r\n\r\n')
            length = next((int(line.split(b':', 1)[1]) for line in head.splitlines() if line.lower().startswith(b'content-length:')), 0)
            while len(body) < length:
                body += connection.recv(16384)
            request = (head + b'\r\n\r\n' + body).decode()
            lines = request.splitlines()
            authorization = next((line.split(':', 1)[1].strip() for line in lines if line.lower().startswith('authorization:')), None)
            record({'authorization': authorization, 'body': lines[-1]})
            payload = json.dumps(answer).encode() if status == 200 else b''
            connection.sendall(('HTTP/1.1 %d OK\r\nContent-Length: %d\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n' % (status, len(payload))).encode() + payload)
            connection.close()
        s.close()
        """#
        let answerJSON = try String(data: JSONSerialization.data(withJSONObject: answer), encoding: .utf8).unwrap()
        let answersJSON = try String(data: JSONSerialization.data(withJSONObject: answers), encoding: .utf8).unwrap()
        process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/python3")
        process.arguments = ["-c", script, records.path, answersJSON, answerJSON]
        let output = Pipe()
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        try process.run()
        guard let text = output.fileHandleForReading.line,
              let port = UInt16(text.trimmingCharacters(in: .whitespacesAndNewlines)) else {
            process.terminate()
            throw YouTubeTVError.invalidResponse
        }
        self.port = port
    }

    private var requests: [[String: Any]] {
        (try? String(contentsOf: directory.appendingPathComponent("requests.jsonl"), encoding: .utf8))?
            .split(separator: "\n")
            .compactMap { try? JSONSerialization.jsonObject(with: Data($0.utf8)) as? [String: Any] } ?? []
    }

    var authorizations: [String?] {
        requests.map { $0["authorization"] as? String }
    }

    var bodies: [[String: Any]] {
        requests.compactMap {
            guard let body = $0["body"] as? String else { return nil }
            return try? JSONSerialization.jsonObject(with: Data(body.utf8)) as? [String: Any]
        }
    }

    /// Waits for the finite list of answers to be served, so the assertions below see every
    /// request, not only the first one that happened to arrive.
    func waitForRequests() {
        process.waitUntilExit()
    }

    deinit {
        if process.isRunning { process.terminate() }
        try? FileManager.default.removeItem(at: directory)
    }
}

private extension FileHandle {
    var line: String? {
        var data = Data()
        while let byte = try? read(upToCount: 1), !byte.isEmpty {
            if byte == Data([10]) { break }
            data.append(byte)
        }
        return data.isEmpty ? nil : String(decoding: data, as: UTF8.self)
    }
}

private extension Optional where Wrapped == String {
    func unwrap() throws -> String {
        guard let self else { throw YouTubeTVError.invalidResponse }
        return self
    }
}
