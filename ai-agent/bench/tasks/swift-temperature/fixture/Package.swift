// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "Temperature",
    targets: [
        .target(name: "Temperature"),
        .testTarget(name: "TemperatureTests", dependencies: ["Temperature"]),
    ]
)
