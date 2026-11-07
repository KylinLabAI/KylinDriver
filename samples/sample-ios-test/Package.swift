// swift-tools-version:5.9
import PackageDescription

// The iOS sample: one SwiftUI screen over the shared corpus runner, plus a
// command-line entry point for hosts that can run SwiftPM directly.
//
// Both dependencies are named explicitly. SwiftPM derives a path dependency's
// identity from the directory name, and `wrappers/swift` and `e2e/swift` are
// both directories called `swift`, so unnamed `.package(path:)` entries would
// collide. The e2e package names its own dependency `KylinDriver` too, so the
// identities agree across the graph.
let package = Package(
    name: "sample-ios-test",
    platforms: [.iOS(.v16), .macOS(.v13)],
    products: [
        .library(name: "SampleIOSTestKit", targets: ["SampleIOSTestKit"]),
        .executable(name: "sample-ios-test", targets: ["sample-ios-test"]),
    ],
    dependencies: [
        .package(name: "KylinDriver", path: "../../wrappers/swift"),
        .package(name: "KylinDriverE2E", path: "../e2e/swift"),
    ],
    targets: [
        .target(
            name: "SampleIOSTestKit",
            dependencies: [
                .product(name: "KylinDriver", package: "KylinDriver"),
                .product(name: "KylinDriverE2E", package: "KylinDriverE2E"),
            ]
        ),
        .executableTarget(
            name: "sample-ios-test",
            dependencies: ["SampleIOSTestKit"]
        ),
    ]
)
