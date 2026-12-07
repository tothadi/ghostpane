# Template of Casks/ghostpane.rb in tothadi/homebrew-tap: the release workflow fills in the @...@ values.
cask "ghostpane" do
  arch arm: "arm64", intel: "x86_64"

  version "@VERSION@"
  sha256 arm:   "@SHA256_MACOS_ARM64@",
         intel: "@SHA256_MACOS_X86_64@"

  url "https://github.com/tothadi/ghostpane/releases/download/v#{version}/ghostpane-#{version}-macos-#{arch}.zip"
  name "GhostPane"
  desc "Web browser built for AI agents"
  homepage "https://github.com/tothadi/ghostpane"

  depends_on macos: ">= :monterey"

  app "GhostPane.app"
  binary "#{appdir}/GhostPane.app/Contents/MacOS/ghostpane"

  # The app is signed ad hoc, not notarized: clearing the download quarantine keeps macOS from blocking the first
  # launch, also when an MCP client (not Finder) starts it.
  postflight do
    system_command "/usr/bin/xattr",
                   args: ["-dr", "com.apple.quarantine", "#{appdir}/GhostPane.app"]
  end
end
