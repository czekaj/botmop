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
# It names a filter for one of its files, as a project that keeps large files
# elsewhere does. No filter of that name is set up.
echo 'Notes that a filter would read.' > NOTES.txt
echo 'NOTES.txt filter=sample' > .gitattributes
$git init --quiet
$git add .
$git commit --quiet --message "A dependency"
$git tag 1.0.0
git clone --quiet --bare /srv/source /srv/git/swift-dep.git
git daemon --base-path=/srv/git --export-all --listen=127.0.0.1 --detach

# A second one wraps C code that it keeps in a submodule, as packages around a
# C library do. That code has a submodule too, fetched without its history.
publish() {
  $git -C "/srv/$1" add .
  $git -C "/srv/$1" commit --quiet --message "Sample $2"
  $git -C "/srv/$1" tag --annotate --message "Sample $2" "$2"
  git -C "/srv/$1" push --quiet --all "/srv/git/$1.git"
  git -C "/srv/$1" push --quiet --tags "/srv/git/$1.git"
}
for name in c-inner c-code swift-wrap; do
  $git init --quiet "/srv/$name"
  $git init --quiet --bare "/srv/git/$name.git"
done
echo '#define WRAPPED 1' > /srv/c-inner/inner.h
publish c-inner 1.0.0
echo '#define WRAPPED 2' > /srv/c-inner/inner.h
publish c-inner 2.0.0
cd /srv/c-code
$git submodule --quiet add git://127.0.0.1/c-inner.git deps/inner
git config --file .gitmodules submodule.deps/inner.shallow true
# The address can also start from where the C code itself was fetched.
git config --file .gitmodules submodule.deps/inner.url ../c-inner.git
printf '#include "deps/inner/inner.h"\nint wrapped(void) { return WRAPPED; }\n' > code.c
publish c-code 1.0.0
# The commit it names is not the newest one by the time it is fetched, so Git
# has to ask the server for it by its name.
echo '#define WRAPPED 3' > /srv/c-inner/inner.h
publish c-inner 3.0.0
# A release that is on no branch, as projects that patch an old version have.
$git checkout --quiet --detach
echo 'A patch.' > PATCH
$git add .
$git commit --quiet --message "A patch"
$git tag --annotate --message "A patch" 1.0.1
git push --quiet /srv/git/c-code.git 1.0.1
$git checkout --quiet main
mkdir -p /srv/swift-wrap/Sources/Wrap/include
cd /srv/swift-wrap
$git submodule --quiet add git://127.0.0.1/c-code.git Sources/Wrap/code
echo 'int wrapped(void);' > Sources/Wrap/include/wrap.h
cat > Package.swift <<'END'
// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "Wrap",
    products: [.library(name: "Wrap", targets: ["Wrap"])],
    targets: [.target(name: "Wrap", sources: ["code/code.c"])]
)
END
publish swift-wrap 1.0.0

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

cp -R /real/swift /real/swift-native
cp -R /real/swift /real/swift-caches

# The first copy fetches the wrapper before its next version is out and then
# updates it. That leaves the C code's new commits stored one file at a time,
# where a new clone has them all in one.
cd /real/swift
swift package resolve
cd /srv/c-code
echo '/* The next version. */' >> code.c
publish c-code 1.1.0
git -C /srv/swift-wrap/Sources/Wrap/code pull --quiet
publish swift-wrap 1.1.0
cd /real/swift
swift package update

run() {
  swift build "$@" --configuration release
  swift test "$@"
  # Last, because this one starts the program instead of ending the way the
  # others do, so SwiftPM's marker in the build folder stays as the tests left it.
  swift run "$@" App
}
# Swift 6.4 changed the build system and what it leaves in the build folder.
# The one from before is still in use, so a second copy is built with it.
run --build-system swiftbuild
cd /real/swift-native
run --build-system native
# A third keeps in its build folder the two caches that otherwise sit in the
# home folder, as an agent does where it can't write there.
cd /real/swift-caches
export SWIFTPM_MODULECACHE_OVERRIDE="$PWD/.build/ModuleCache"
export CLANG_MODULE_CACHE_PATH="$PWD/.build/ModuleCache"
run --cache-path .build/PackageCache
