// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "Email",
    targets: [
        .target(name: "Email"),
        .testTarget(name: "EmailTests", dependencies: ["Email"]),
    ]
)
