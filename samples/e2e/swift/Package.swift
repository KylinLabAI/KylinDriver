// swift-tools-version:5.9
import PackageDescription

// The Swift twin of `samples/e2e/java` and `samples/e2e/rust`: the shared corpus
// (11 op cases + XE-01 … XE-20) over the thin `wrappers/swift` binding, writing
// the frozen report document `test/runners/report.py` compares.
//
// `KylinDriverE2E` is a library so the iOS sample app can run the corpus in
// process; `kylindriver-e2e` is the desktop command-line entry point.
//
// The dependency is named explicitly: SwiftPM derives a path dependency's
// identity from the directory name, and both this package's dependency
// (`wrappers/swift`) and this package itself are directories called `swift`,
// so an unnamed `.package(path:)` would collide with `../../e2e/swift` in a
// consumer that depends on both.
let package = Package(
    name: "kylindriver-e2e",
    platforms: [.macOS(.v13), .iOS(.v16)],
    products: [
        .library(name: "KylinDriverE2E", targets: ["KylinDriverE2E"]),
        .executable(name: "kylindriver-e2e", targets: ["kylindriver-e2e"]),
    ],
    dependencies: [
        .package(name: "KylinDriver", path: "../../../wrappers/swift"),
    ],
    targets: [
        .target(
            name: "KylinDriverE2E",
            dependencies: [.product(name: "KylinDriver", package: "KylinDriver")]
        ),
        .executableTarget(
            name: "kylindriver-e2e",
            dependencies: ["KylinDriverE2E"]
        ),
    ]
)
