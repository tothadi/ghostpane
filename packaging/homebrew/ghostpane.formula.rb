# Template of Formula/ghostpane.rb in tothadi/homebrew-tap (Linux; macOS uses the cask): the release workflow fills
# in the @...@ values.
class Ghostpane < Formula
  desc "Web browser built for AI agents"
  homepage "https://github.com/tothadi/ghostpane"
  url "https://github.com/tothadi/ghostpane/releases/download/v@VERSION@/ghostpane-@VERSION@-linux-x86_64.tar.gz"
  version "@VERSION@"
  sha256 "@SHA256_LINUX_X86_64@"
  license "MIT"

  depends_on arch: :x86_64
  depends_on :linux

  def install
    # The binary finds libcef.so and the CEF resources beside itself (rpath $ORIGIN).
    libexec.install Dir["*"]
    bin.install_symlink libexec/"ghostpane"
  end

  def caveats
    <<~EOS
      Chromium's sandbox needs unprivileged user namespaces. Where they are restricted (Ubuntu 23.10 and later),
      GhostPane stops at start until its SUID helper is root-owned:
        sudo chown root:root #{opt_libexec}/chrome-sandbox
        sudo chmod 4755 #{opt_libexec}/chrome-sandbox
      On Ubuntu and Debian, the .deb from the GitHub release sets this up by itself.
    EOS
  end

  test do
    assert_match "usage: ghostpane", shell_output("#{bin}/ghostpane --help 2>&1", 2)
  end
end
