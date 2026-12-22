# This file is written by the release job of jaimebuildsthings/playpen from
# .github/formula/pen.rb there. Change it there, not in the tap.
# release: {{tag}} {{revision}}
class Pen < Formula
  desc "Run a coding agent in a locked-down container on a git repo"
  homepage "https://github.com/jaimebuildsthings/playpen"
  license "MIT"

  # A build of the tagged commit for each kind of Mac, which the release job
  # attaches to the release before it writes this file. The url goes in a
  # stable block: brew style allows no url in a top-level on_arm.
  stable do
    on_arm do
      url "https://github.com/jaimebuildsthings/playpen/releases/download/{{tag}}/pen-{{version}}-aarch64-apple-darwin.tar.gz"
      sha256 "{{sha256_aarch64}}"
    end
    on_intel do
      url "https://github.com/jaimebuildsthings/playpen/releases/download/{{tag}}/pen-{{version}}-x86_64-apple-darwin.tar.gz"
      sha256 "{{sha256_x86_64}}"
    end
  end

  head do
    url "https://github.com/jaimebuildsthings/playpen.git", branch: "main"

    depends_on "rust" => :build
  end

  depends_on :macos

  def install
    # A release is a prebuilt binary; only --HEAD builds from source.
    if build.head?
      system "cargo", "install", *std_cargo_args
    else
      bin.install "pen"
    end
    # pen finds these at <prefix>/share/playpen, next to its binary.
    (share/"playpen").install "providers.toml", "harnesses", "base", "gateway", "file-fence"
  end

  def caveats
    <<~EOS
      pen runs its agents with Podman, which this formula does not install,
      so that it works with Podman Desktop too. Without it:
        brew install podman
      Then give pen a Podman machine of its own:
        podman machine init playpen --memory 8192 --volume $HOME/Code:$HOME/Code
        podman machine start playpen
    EOS
  end

  test do
    # The release job checks that Cargo.toml declares the version of the tag.
    assert_equal "pen #{version}\n", shell_output("#{bin}/pen --version")
    # --help reads providers.toml and lists the harnesses, so it checks that
    # pen finds its files in share/playpen.
    output = shell_output("#{bin}/pen --help")
    assert_match "Usage: pen", output
    assert_match "pi", output
    assert_path_exists share/"playpen/providers.toml"
  end
end
