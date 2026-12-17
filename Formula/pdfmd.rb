class Pdfmd < Formula
  desc "Fast, dependency-free PDF to Markdown converter"
  homepage "https://colesmcintosh.github.io/pdfmd/"
  version "0.5.0"
  license "MIT"

  depends_on :macos

  on_arm do
    url "https://github.com/colesmcintosh/pdfmd/releases/download/v0.5.0/pdfmd-aarch64-apple-darwin.tar.gz"
    sha256 "9ed775cce15a3af5b141d5f8578f0b2b5d09ae809147a332c6c9661b06c82356"
  end

  on_intel do
    url "https://github.com/colesmcintosh/pdfmd/releases/download/v0.5.0/pdfmd-x86_64-apple-darwin.tar.gz"
    sha256 "09dc2ff500f648a5cc429ff91a0fc96111002178b13a75809d9a7cb5e52d16d0"
  end

  def install
    bin.install "pdfmd"
  end

  test do
    assert_equal "pdfmd #{version}", shell_output("#{bin}/pdfmd --version").strip
  end
end
