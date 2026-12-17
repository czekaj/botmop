# Each release replaces this file. Change scripts/formula.sh instead.
class Botmop < Formula
  desc "Reclaim space from idle Git worktrees used by coding agents"
  homepage "https://github.com/czekaj/botmop"
  version "0.2.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/czekaj/botmop/releases/download/v0.2.0/botmop-0.2.0-aarch64-apple-darwin.tar.gz"
      sha256 "f6492556310dbcb0fbedc7d689c0412c5f179d4985e199adcded0b5572996c76"
    end
    on_intel do
      url "https://github.com/czekaj/botmop/releases/download/v0.2.0/botmop-0.2.0-x86_64-apple-darwin.tar.gz"
      sha256 "77a55659b691e8ed9c822e9a608bc1e841ec7d9ddafab9331368798dfd65cf5c"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/czekaj/botmop/releases/download/v0.2.0/botmop-0.2.0-aarch64-unknown-linux-musl.tar.gz"
      sha256 "9e3b859ba51cff2f497998811cf539130e199a5fbfd1b7bf21dd6138d229670e"
    end
    on_intel do
      url "https://github.com/czekaj/botmop/releases/download/v0.2.0/botmop-0.2.0-x86_64-unknown-linux-musl.tar.gz"
      sha256 "ecdb3fe8a2b36e8da431a78dbe36b23128e59b27fa777b2fd193abca48ac216f"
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
