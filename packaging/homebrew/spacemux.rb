# Homebrew formula template for the spacemux CLI. NOT SUBMITTED.
# Render with: sh packaging/render-manifests.sh <release-dir> <out-dir>
class Spacemux < Formula
  desc "Persistent terminal workspace with a daemon, tiled panes and snapshots"
  homepage "https://github.com/ashark-ai-05/spacemux"
  url "https://github.com/ashark-ai-05/spacemux/archive/refs/tags/@TAG@.tar.gz"
  sha256 "@SOURCE_SHA256@"
  license "MIT"
  head "https://github.com/ashark-ai-05/spacemux.git", branch: "main"

  depends_on "rust" => :build

  def install
    system "cargo", "install", *std_cargo_args
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/spacemux --version")
  end
end
