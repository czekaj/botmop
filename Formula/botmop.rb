class Botmop < Formula
  desc "Reclaim space from idle Git worktrees used by coding agents"
  homepage "https://github.com/czekaj/botmop"
  license "MIT"
  head "https://github.com/czekaj/botmop.git", branch: "main"

  depends_on "rust" => :build
  depends_on :macos

  def install
    system "cargo", "install", *std_cargo_args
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
