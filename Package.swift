// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "YouTubeTVKit",
    platforms: [.tvOS(.v16), .iOS(.v16), .macOS(.v13)],
    products: [
        .library(name: "YouTubeTVKit", targets: ["YouTubeTVKit"])
    ],
    targets: [
        .binaryTarget(
            name: "YouTubeTVCore",
            path: "Artifacts/YouTubeTVCore.xcframework"
        ),
        .target(
            name: "YouTubeTVKit",
            dependencies: ["YouTubeTVCore"],
            path: "Sources/YouTubeTVKit",
            resources: [.copy("Resources/youtube-playback.js"), .copy("Resources/NSig")],
            linkerSettings: [.linkedFramework("JavaScriptCore")]
        ),
        .testTarget(
            name: "YouTubeTVKitTests",
            dependencies: ["YouTubeTVKit"],
            resources: [.copy("Fixtures")]
        )
    ]
)
