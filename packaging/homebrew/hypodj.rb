# Homebrew formula for HypoDJ: the daemon plus the terminal clients.
# Destined for a FamiliarTools/homebrew-tap repo (not published yet):
#   brew install familiartools/tap/hypodj
#
# HEAD-only until releases are tagged; a tagged release adds `url` + `sha256`
# pointing at the GitHub source tarball, and the tap's CI can then bottle it.
class Hypodj < Formula
  desc "DJ that speaks MPD and plays your OpenSubsonic library"
  homepage "https://github.com/FamiliarTools/hypodj"
  license :cannot_represent # FSL-1.1-MIT: source-available, MIT two years after each release
  head "https://github.com/FamiliarTools/hypodj.git", branch: "master"

  depends_on "pkgconf" => :build
  depends_on "rust" => :build
  depends_on "mpv"

  def install
    bins = %w[hypodj djc dj dj-gui dj-mcp]
    system "cargo", "build", "--locked", "--release", *bins.flat_map { |b| ["--bin", b] }
    bins.each { |b| bin.install "target/release/#{b}" }
    generate_completions_from_executable(bin/"djc", "--completions", shells: [:fish], shell_parameter_format: :none)
    (fish_completion/"dj.fish").write Utils.safe_popen_read(bin/"dj", "--completions", "fish")
    pkgshare.install "packaging/config.toml.example"
  end

  def caveats
    <<~EOS
      Put your OpenSubsonic server in the config, then start the daemon:
        mkdir -p ~/.config/hypodj
        cp #{opt_pkgshare}/config.toml.example ~/.config/hypodj/config.toml
        chmod 600 ~/.config/hypodj/config.toml
        brew services start hypodj
      Then: dj (listening shell), djc (agent and script CLI), dj-gui (TUI).
    EOS
  end

  service do
    run [opt_bin/"hypodj", "#{Dir.home}/.config/hypodj/config.toml"]
    environment_variables HYPODJ_AUDIO: "device"
    keep_alive successful_exit: false
    process_type :interactive
    log_path var/"log/hypodj.log"
    error_log_path var/"log/hypodj.log"
  end

  test do
    assert_match "hypodj", shell_output("#{bin}/hypodj --version")
    assert_match "djc", shell_output("#{bin}/djc --completions fish")
  end
end
