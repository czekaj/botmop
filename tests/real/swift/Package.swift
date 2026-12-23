// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "Sample",
    dependencies: [
        .package(url: "git://127.0.0.1/swift-dep.git", from: "1.0.0"),
        // This one keeps C code in a submodule.
        .package(url: "git://127.0.0.1/swift-wrap.git", from: "1.0.0"),
    ],
    targets: [
        .executableTarget(name: "App", dependencies: ["Lib"]),
        .target(
            name: "Lib",
            dependencies: [
                .product(name: "Dep", package: "swift-dep"),
                .product(name: "Wrap", package: "swift-wrap"),
            ],
            // A test certificate is named like local data. The build copies
            // it unchanged.
            resources: [.copy("notes.txt"), .copy("cert.pem")],
            plugins: ["Gen"]
        ),
        .testTarget(name: "LibTests", dependencies: ["Lib"]),
        .plugin(name: "Gen", capability: .buildTool(), dependencies: ["Tool"]),
        .binaryTarget(name: "Tool", path: "Tool.artifactbundle.zip"),
    ]
)
