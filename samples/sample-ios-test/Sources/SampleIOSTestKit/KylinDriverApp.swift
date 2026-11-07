import SwiftUI

/// The sample app's entry point.
///
/// The same folder is compiled twice: as the `SampleIOSTestKit` library by
/// SwiftPM (so the CLI target can link it) and directly by the XcodeGen app
/// target. `@main` only takes effect in the app target.
@main
public struct KylinDriverApp: App {
    public init() {}

    public var body: some Scene {
        WindowGroup {
            ContentView()
        }
    }
}
