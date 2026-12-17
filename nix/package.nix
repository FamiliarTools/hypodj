{ lib
, stdenv
, callPackage
, bash
, rustPlatform
, python3
, pkg-config
, mpv-unwrapped
, makeWrapper
# Runtime tools for on-demand now-playing recognition (task f7vnd3i): ffmpeg
# captures a short side-band clip of the stream, songrec (open-source Shazam)
# fingerprints it. Put on the daemon's PATH by the wrapper below so the feature is
# self-contained (no host configuration change). ffmpeg-headless is the leaner
# closure and is sufficient - only wav capture is used.
, songrec
, ffmpeg-headless
# The classic Essentia extractor for hypodj-mir (bpm, key, beats, loudness); a
# static 11 MB binary run as a child process.
, essentia-extractor
# `ssh` for the NAS trash door (`[acquire.door]`): remove / restore move library
# files through an ssh forced command on the NAS, never over NFS.
, openssh
# DISPLAY-only enrichment (from flake.nix): the semver read from Cargo.toml and
# the HYPODJ_BUILD_INFO grammar baked into the runtime env (the nix sandbox has
# no .git, so this is what `hypodj --version` shows).
, buildInfo ? ""
, cargoVersion ? "0.1.0"
}:

let
  # The paid-bundle check (packaging/scripts/third-party-licences.py) marks this
  # package NON-PAID, with this reason printed in every report. It is not an
  # allow entry: the check still lists everything accepted under it.
  nonPaidReason = "The Nix flake is not sold: it is the source build for people who run Nix, "
    + "and no paid channel distributes it. Its hypodj package installs hypodj-mir, which "
    + "reaches the AGPL-3.0 Essentia extractor (essentia-extractor) as a child process "
    + "through its wrapper's PATH (never linked). That is accepted only because this "
    + "artefact is never sold; it has to change (hypodj-mir out, or Essentia replaced) "
    + "before any paid Nix distribution.";
  licenceOf = p:
    let l = p.meta.license or null;
        ls = if builtins.isList l then l else if l == null then [ ] else [ l ];
    in lib.concatMapStringsSep " AND " (x: x.spdxId or x.shortName or "") ls;
  # What the wrappers below put on PATH or LD_LIBRARY_PATH: name, licence, via.
  runtimeRoots = [ mpv-unwrapped songrec ffmpeg-headless openssh essentia-extractor ];
  # nixpkgs licence data for everything those inputs bring (nix/licence-map.nix),
  # so the check can judge each wrapper entry: deny by default.
  licenceMap = callPackage ./licence-map.nix { } "hypodj-runtime"
    (runtimeRoots ++ [ stdenv.cc.libc stdenv.cc.cc.lib bash ]);
  runtimeDeps = lib.concatMapStrings (p: "${lib.getName p}\t${licenceOf p}\twrapper PATH or LD_LIBRARY_PATH\n")
    [ mpv-unwrapped songrec ffmpeg-headless openssh essentia-extractor ];
in

# Plain Cargo workspace with a committed Cargo.lock -> buildRustPackage is the
# lower-footprint choice over crane. Only the `hypodj` daemon bin is installed;
# probe/play-probe are dev-only provers.
rustPlatform.buildRustPackage {
  pname = "hypodj";
  version = cargoVersion;

  src = lib.cleanSource ../.;

  cargoLock.lockFile = ../Cargo.lock;

  nativeBuildInputs = [ pkg-config makeWrapper python3 ];
  # mpv.pc (for libmpv2-sys at build) + libmpv.so (DT_NEEDED at runtime).
  buildInputs = [ mpv-unwrapped ];

  # Install the daemon and the offline feature batch (hypodj-mir). probe/play-probe
  # are live-server provers, not something a deployed service needs.
  cargoBuildFlags = [ "--bin" "hypodj" "--bin" "hypodj-mir" ];

  # NL asks the rules miss go to the shared local model service (gpud)
  # over its socket. Dormant without the socket: the rules answer alone, so this
  # costs nothing where the service is absent. Plain serde, no model runtime.
  buildFeatures = [ "hypodj-daemon/llm-gpud" ];
  # The check phase tests hypodj-core alone, which has no such feature.
  checkFeatures = [ ];

  # Run only the cheap, offline hypodj-core tests (config parse + null-player
  # transitions). Scoping this keeps the check phase from compiling the
  # probe/play-probe bins (reqwest/rustls/aws-lc-rs) under the 2-core cap.
  doCheck = true;
  cargoTestFlags = [ "-p" "hypodj-core" ];

  # ffmpeg/ffprobe for the check phase too, not only the wrapper. The exactness of the
  # 12.000 s songrec sample and the tape's `-c copy` re-cut are ffmpeg behaviours that
  # differ by CODEC (a cut flush against a declared duration is exact on PCM and short on
  # mp3), so the tests that prove them have to be able to run a real one. Already in this
  # derivation's closure via the wrapper below, so it costs no extra build.
  nativeCheckInputs = [ ffmpeg-headless ];

  # libmpv2-sys uses pkg-config to find mpv at build time.
  PKG_CONFIG_PATH = "${mpv-unwrapped.dev}/lib/pkgconfig";

  # LOAD-BEARING, not insurance: libmpv2-sys emits a bare
  # `cargo:rustc-link-lib=mpv` (hard DT_NEEDED libmpv.so.2) with no link-search,
  # so buildRustPackage does not reliably bake the RPATH. Without this wrap the
  # binary fails in ld.so at exec, BEFORE main() - the NullPlayer fallback (which
  # only covers an Mpv::init Err) never runs. LD_LIBRARY_PATH points at the dir
  # that actually contains libmpv.so.2.
  # --set-default so an explicit runtime HYPODJ_BUILD_INFO still wins; the baked
  # value is what makes `--version` show the hash on a nix build (no .git here).
  postInstall = ''
    wrapProgram $out/bin/hypodj \
      --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath [ mpv-unwrapped ]} \
      --prefix PATH : ${lib.makeBinPath [ songrec ffmpeg-headless openssh ]} \
      --set-default HYPODJ_BUILD_INFO ${lib.escapeShellArg buildInfo}
    # hypodj-mir links hypodj-core (so libmpv) and runs Essentia's classic
    # extractor as a CHILD process (AGPL, never linked). The learned-heads models
    # are NOT here: they are the separate `mir-models` output (CC BY-NC-SA 4.0).
    wrapProgram $out/bin/hypodj-mir \
      --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath [ mpv-unwrapped ]} \
      --prefix PATH : ${lib.makeBinPath [ essentia-extractor ]}
    # The TF heads helper hypodj-mir runs under --tf-python (the module's
    # services.hypodj.features.models points --tf-script here).
    install -Dm444 tools/mir/mir_tf.py $out/share/hypodj/mir_tf.py

    # The Rust crates compiled into these binaries, with their licence texts
    # (offline, from the vendored sources), then the paid-bundle check on what
    # this package installs and reaches: the runtime inputs its wrappers put on
    # PATH or load, with their nixpkgs licences. This package is checked as
    # NON-PAID (see nonPaidReason above); flake.nix checks its whole closure.
    python3 packaging/scripts/third-party-licences.py generate \
      --target ${stdenv.hostPlatform.rust.rustcTarget} \
      --exceptions packaging/licence-exceptions.txt \
      "--cargo-arg=--features=hypodj-daemon/llm-gpud" \
      --bin hypodj --bin hypodj-mir \
      $out/share/doc/hypodj/THIRD-PARTY-CRATES.txt
    install -Dm444 LICENSE.md $out/share/doc/hypodj/LICENSE.md
    printf '%s' ${lib.escapeShellArg runtimeDeps} > runtime-deps.tsv
    python3 packaging/scripts/third-party-licences.py check \
      --exceptions packaging/licence-exceptions.txt --deps runtime-deps.tsv \
      --licence-map ${licenceMap} \
      --non-paid ${lib.escapeShellArg nonPaidReason} $out
  '';

  passthru = { inherit nonPaidReason runtimeRoots; };

  meta = {
    description = "MPD-speaking OpenSubsonic client daemon (the DJ underneath)";
    mainProgram = "hypodj";
    # FSL-1.1-MIT is source-available (free = false in nixpkgs) until each
    # release converts to MIT after two years; consumers need allowUnfree or a
    # predicate. The flake's own pkgs allow exactly these two packages.
    license = lib.licenses.fsl11Mit;
  };
}
