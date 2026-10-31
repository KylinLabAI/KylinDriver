// swift-tools-version:5.9
import PackageDescription

// Thin Swift binding over the `libkylindriver` C ABI, plus the two UI
// components from docs/engineering/ui_design.md: the provider chooser (§4.1)
// and the inline sync indicator (§4.6).
//
// The package deliberately does NOT link the dylib at build time: it loads it
// at run time (see Abi.swift) so that a host can ship the prebuilt binary from
// `build/<os-arch>/<config>/lib/` and keep its own copy up to date, exactly like the Dart
// and Python wrappers. Linking would also force `unsafeFlags` linker paths on
// every consumer, which SPM refuses for packages consumed as a dependency.
let package = Package(
    name: "KylinDriver",
    platforms: [.macOS(.v13), .iOS(.v16)],
    products: [
        .library(name: "KylinDriver", targets: ["KylinDriver"]),
    ],
    targets: [
        // Declares the cbindgen-generated types only (no `link` directive), so
        // the struct layouts are compiler-checked against the real header.
        .systemLibrary(name: "CDriver", path: "Sources/CDriver"),
        .target(name: "KylinDriver", dependencies: ["CDriver"]),
        .testTarget(name: "KylinDriverTests", dependencies: ["KylinDriver"]),
    ]
)
