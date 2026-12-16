# Homebrew formula for HypoDJ: the daemon plus the terminal clients.
# Destined for a FamiliarTools/homebrew-tap repo (not published yet):
#   brew install familiartools/tap/hypodj
#
# HEAD-only until releases are tagged, so for now: brew install --HEAD ...
# A tagged release adds `url` + `sha256` pointing at the GitHub source tarball,
# and the tap's CI can then bottle it.
# Update: brew upgrade --fetch-HEAD hypodj
class Hypodj < Formula
  desc "DJ that speaks MPD and plays your OpenSubsonic library"
  homepage "https://github.com/FamiliarTools/hypodj"
  license :cannot_represent # FSL-1.1-MIT: source-available, MIT two years after each release
  head "https://github.com/FamiliarTools/hypodj.git", branch: "master"

  depends_on "pkgconf" => :build
  depends_on "python" => :build # the third-party licence notice generator
  depends_on "rust" => :build
  depends_on "mpv" # brings ffmpeg, which tape and recognition run

  def install
    bins = %w[hypodj djc dj dj-gui dj-mcp]
    system "cargo", "build", "--locked", "--release", *bins.flat_map { |b| ["--bin", b] }
    bins.each { |b| bin.install "target/release/#{b}" }
    %w[djc dj].each do |b|
      (fish_completion/"#{b}.fish").write Utils.safe_popen_read(bin/b, "--completions", "fish")
    end
    pkgshare.install "packaging/config.toml.example"
    # The Rust crates compiled into those binaries, with their licence texts.
    system Formula["python"].opt_libexec/"bin/python3", "packaging/scripts/third-party-licences.py", "generate",
           "--exceptions", "packaging/licence-exceptions.txt",
           *bins.flat_map { |b| ["--bin", b] }, "THIRD-PARTY-CRATES.txt"
    prefix.install "THIRD-PARTY-CRATES.txt"
  end

  def post_install
    (var/"hypodj").mkpath
  end

  def caveats
    <<~EOS
      Put your OpenSubsonic server in the config, then start the daemon:
        mkdir -p ~/.config/hypodj
        cp #{opt_pkgshare}/config.toml.example ~/.config/hypodj/config.toml
        chmod 600 ~/.config/hypodj/config.toml
        brew services start hypodj
      Do not also run the tarball's hypodj-install-launchd: that is a second
      agent for the same daemon on the same port.
      Then: dj (listening shell), djc (agent and script CLI), dj-gui (TUI).
    EOS
  end

  service do
    run [opt_bin/"hypodj", "#{Dir.home}/.config/hypodj/config.toml"]
    # Resume and the offline store need a state dir (StateDirectory= on Linux).
    # std_service_path_env puts Homebrew's bin on PATH for ffmpeg (tape, recognition).
    environment_variables HYPODJ_AUDIO: "device", STATE_DIRECTORY: var/"hypodj", PATH: std_service_path_env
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
