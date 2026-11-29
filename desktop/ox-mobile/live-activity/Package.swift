// swift-tools-version: 6.0

import PackageDescription

let package = Package(
    name: "OXLiveActivityPrototype",
    platforms: [
        .iOS(.v17),
    ],
    products: [
        .library(
            name: "OXLiveActivityPrototype",
            targets: ["OXLiveActivityPrototype"]
        ),
        .library(
            name: "OXLiveActivityWidget",
            targets: ["OXLiveActivityWidget"]
        ),
    ],
    targets: [
        .target(name: "OXSessionActivity"),
        .target(
            name: "OXSessionLiveActivity",
            dependencies: ["OXSessionActivity"]
        ),
        .target(
            name: "OXLiveActivityPrototype",
            dependencies: ["OXSessionActivity", "OXSessionLiveActivity"]
        ),
        .target(
            name: "OXLiveActivityWidget",
            dependencies: ["OXSessionActivity"]
        ),
        .testTarget(
            name: "OXSessionActivityTests",
            dependencies: ["OXSessionActivity"]
        ),
        .testTarget(
            name: "OXSessionLiveActivityTests",
            dependencies: ["OXSessionLiveActivity"]
        ),
    ]
)
