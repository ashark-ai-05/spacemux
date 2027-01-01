# Homebrew cask template for the spacemux desktop app. NOT SUBMITTED.
# Render with: sh packaging/render-manifests.sh <release-dir> <out-dir>
cask "spacemux-desktop" do
  version "@VERSION@"

  on_arm do
    sha256 "@SHA_DMG_MACOS_AARCH64@"
    url "https://github.com/ashark-ai-05/spacemux/releases/download/v#{version}/spacemux-desktop-#{version}-macos-aarch64.dmg"
  end
  on_intel do
    sha256 "@SHA_DMG_MACOS_X86_64@"
    url "https://github.com/ashark-ai-05/spacemux/releases/download/v#{version}/spacemux-desktop-#{version}-macos-x86_64.dmg"
  end

  name "spacemux"
  desc "Desktop app for the spacemux terminal workspace"
  homepage "https://github.com/ashark-ai-05/spacemux"

  app "spacemux.app"

  caveats <<~EOS
    spacemux desktop builds are not notarized yet. On first launch, macOS may
    block the app. Open System Settings > Privacy & Security and choose
    "Open Anyway", or run: xattr -dr com.apple.quarantine /Applications/spacemux.app
  EOS
end
