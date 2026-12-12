import Foundation
import JavaScriptCore

/// Solves YouTube's n-parameter challenges with the solver yt-dlp and SmartTube use, run in
/// JavaScriptCore. YouTube ties a stream address to the n value its player script derives from
/// the one in the address; the address is refused until the value is replaced.
enum NSigSolver {
    static func solve(_ challenges: [String], playerScript: String) async throws -> [String: String] {
        guard !challenges.isEmpty else { return [:] }
        return try await withCheckedThrowingContinuation { continuation in
            queue.async {
                do {
                    continuation.resume(returning: try runtime.solve(challenges, playerScript: playerScript))
                } catch {
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    private static let queue = DispatchQueue(label: "YouTubeTVKit.nsig-solver")
    private static let runtime = NSigRuntime()
}

private final class NSigRuntime: @unchecked Sendable {
    private var context: JSContext?
    private var preprocessed: (script: String, code: String)?
    private var failure: String?

    func solve(_ challenges: [String], playerScript: String) throws -> [String: String] {
        let context = try makeContext()
        context.setObject(playerScript, forKeyedSubscript: "ytPlayerSource" as NSString)
        let challengesData = try JSONSerialization.data(withJSONObject: challenges)
        let challengesText = String(decoding: challengesData, as: UTF8.self)
        let input: String
        if let cached = preprocessed, cached.script == playerScript {
            context.setObject(cached.code, forKeyedSubscript: "ytPreprocessedPlayer" as NSString)
            input = "jsc({type:'preprocessed', preprocessed_player: ytPreprocessedPlayer, "
                + "requests: [{type:'n', challenges: \(challengesText)}]})"
        } else {
            input = "jsc({type:'player', player: ytPlayerSource, "
                + "requests: [{type:'n', challenges: \(challengesText)}], output_preprocessed: true})"
        }

        failure = nil
        let result = context.evaluateScript(input)
        if let failure {
            throw YouTubeTVError.playbackExtensionFailed("The n-parameter solver failed: \(failure)")
        }
        guard let result, result.isObject, let object = result.toDictionary() else {
            throw YouTubeTVError.invalidResponse
        }
        if object["type"] as? String == "error" {
            throw solverFailure(object["error"] as? String)
        }
        guard let responses = object["responses"] as? [[String: Any]],
              let first = responses.first else {
            throw YouTubeTVError.invalidResponse
        }
        if first["type"] as? String == "error" {
            throw solverFailure(first["error"] as? String)
        }
        guard let data = first["data"] as? [String: String] else {
            throw YouTubeTVError.invalidResponse
        }
        if let code = object["preprocessed_player"] as? String, !code.isEmpty {
            preprocessed = (playerScript, code)
        }
        return data
    }

    private func solverFailure(_ message: String?) -> YouTubeTVError {
        .playbackExtensionFailed("The n-parameter solver failed. \(message ?? "YouTube's player script changed.")")
    }

    private func makeContext() throws -> JSContext {
        if let context { return context }
        guard let context = JSContext() else {
            throw YouTubeTVError.playbackExtensionFailed("JavaScript could not be started.")
        }
        context.exceptionHandler = { [weak self] _, exception in
            self?.failure = exception?.toString()
        }
        for name in ["polyfill", "meriyah-6.1.4.min", "astring-1.9.0.min", "yt.solver.core"] {
            guard let url = Bundle.module.url(forResource: name, withExtension: "js", subdirectory: "NSig"),
                  let source = try? String(contentsOf: url, encoding: .utf8) else {
                throw YouTubeTVError.playbackExtensionFailed("The n-parameter solver is missing.")
            }
            failure = nil
            context.evaluateScript(source)
            if let failure {
                throw YouTubeTVError.playbackExtensionFailed("The n-parameter solver failed: \(failure)")
            }
        }
        self.context = context
        return context
    }
}
