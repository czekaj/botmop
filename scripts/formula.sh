#!/bin/sh
# Print the Homebrew formula for one version. It installs the downloads listed
# in a SHA256SUMS file. Each release saves this in czekaj/homebrew-tap.
# Usage: scripts/formula.sh VERSION SHA256SUMS [FOLDER_URL]
set -eu
version=$1
sums=$2
base=${3:-https://github.com/czekaj/botmop/releases/download/v$version}
download() {
  file="botmop-$version-$1.tar.gz"
  sum=$(awk -v file="$file" '$2 == file { print $1 }' "$sums")
  if [ "${#sum}" -ne 64 ]; then
    echo "$sums has no checksum for $file" >&2
    exit 1
  fi
  printf '      url "%s/%s"\n      sha256 "%s"\n' "$base" "$file" "$sum"
}
mac_arm=$(download aarch64-apple-darwin)
mac_intel=$(download x86_64-apple-darwin)
linux_arm=$(download aarch64-unknown-linux-musl)
linux_intel=$(download x86_64-unknown-linux-musl)
cat <<RUBY
# Each Botmop release replaces this file. To change it, edit scripts/formula.sh
# in https://github.com/czekaj/botmop.
class Botmop < Formula
  desc "Reclaim space from idle Git worktrees used by coding agents"
  homepage "https://github.com/czekaj/botmop"
  version "$version"
  license "MIT"

  on_macos do
    on_arm do
$mac_arm
    end
    on_intel do
$mac_intel
    end
  end

  on_linux do
    on_arm do
$linux_arm
    end
    on_intel do
$linux_intel
    end
  end

  head do
    url "https://github.com/czekaj/botmop.git", branch: "main"
    depends_on "rust" => :build
  end

  def install
    if build.head?
      system "cargo", "install", *std_cargo_args
    else
      bin.install "botmop"
    end
    generate_completions_from_executable(bin/"botmop", "completions")
  end

  def caveats
    <<~EOS
      Clean up finished Codex and Claude Code worktrees every hour:
        botmop on
      Before you uninstall Botmop, remove its background job:
        botmop off
    EOS
  end

  test do
    system "git", "init", "-b", "main"
    (testpath/"README.md").write "Fixture"
    system "git", "add", "README.md"
    system "git", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid", "commit", "-m", "Fixture"
    report = JSON.parse(shell_output("#{bin}/botmop scan --repo . --json"))
    assert_equal 0, report.fetch("ready_bytes")
    assert_empty report.fetch("rows")
  end
end
RUBY
