#!/bin/sh
# Build the sample Swift package with the published toolchain. Runs inside an
# image, where the dependency comes from a Git server on the same machine.
set -eu
git="git -c user.name=Sample -c user.email=sample@example.invalid -c init.defaultBranch=main"

# The package the sample depends on.
mkdir -p /srv/source/Sources/Dep
cd /srv/source
cat > Package.swift <<'END'
// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "Dep",
    products: [.library(name: "Dep", targets: ["Dep"])],
    targets: [.target(name: "Dep")]
)
END
echo 'public func greeting() -> String { "hello" }' > Sources/Dep/Dep.swift
$git init --quiet
$git add .
$git commit --quiet --message "A dependency"
$git tag 1.0.0
git clone --quiet --bare /srv/source /srv/git/swift-dep.git
git daemon --base-path=/srv/git --export-all --listen=127.0.0.1 --detach

# A prebuilt tool, packed the way SwiftPM downloads one.
cd /real/swift
mkdir -p Tool.artifactbundle/bin
cat > Tool.artifactbundle/info.json <<'END'
{
  "schemaVersion": "1.0",
  "artifacts": {
    "tool": {
      "type": "executable",
      "version": "1.0.0",
      "variants": [
        {
          "path": "bin/tool",
          "supportedTriples": ["aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"]
        }
      ]
    }
  }
}
END
printf '#!/bin/sh\necho "public let generated = 1" > "$1"\n' > Tool.artifactbundle/bin/tool
perl -MIO::Compress::Zip=zip -e '
  zip [qw(Tool.artifactbundle/info.json Tool.artifactbundle/bin/tool)] => "Tool.artifactbundle.zip",
    ExtAttr => 0100755 << 16 or die "zip failed"'
rm -r Tool.artifactbundle

# Swift 6.4 changed the build system and what it leaves in the build folder.
# The one from before is still in use, so a second copy is built with it.
cp -R /real/swift /real/swift-native
for system in swiftbuild native; do
  swift build --build-system $system --configuration release
  swift test --build-system $system
  # Last, because this one starts the program instead of ending the way the
  # others do, so SwiftPM's marker in the build folder stays as the tests left it.
  swift run --build-system $system App
  cd /real/swift-native
done
