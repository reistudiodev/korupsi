// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "Stack",
    targets: [
        .target(name: "Stack"),
        .testTarget(name: "StackTests", dependencies: ["Stack"]),
    ]
)
