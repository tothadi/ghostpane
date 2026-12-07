# Template of Casks/ghostpane.rb in tothadi/homebrew-tap: the release workflow fills in the @...@ values.
cask "ghostpane" do
  version "@VERSION@"
  sha256 "@SHA256_MACOS_ARM64@"

  url "https://github.com/tothadi/ghostpane/releases/download/v#{version}/ghostpane-#{version}-macos-arm64.zip"
  name "GhostPane"
  desc "Web browser built for AI agents"
  homepage "https://github.com/tothadi/ghostpane"

  # Apple Silicon only: no Intel build is released.
  depends_on arch: :arm64
  depends_on macos: :monterey

  app "GhostPane.app"
  binary "#{appdir}/GhostPane.app/Contents/MacOS/ghostpane"

  # The app is signed ad hoc, not notarized: clearing the download quarantine keeps macOS from blocking the first
  # launch, also when an MCP client (not Finder) starts it.
  postflight_steps do
    run "/usr/bin/xattr",
        args:           ["-dr", "com.apple.quarantine", "{{appdir}}/GhostPane.app"],
        writable_paths: ["GhostPane.app"],
        writable_base:  :appdir
  end
end
