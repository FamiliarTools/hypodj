{
  description = "hypodj - MPD-speaking OpenSubsonic client daemon";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    let
      # ONE shared module definition, parameterized by flavor. Lives outside the
      # per-system block so the modules evaluate system-independently.
      mkHypodjModule = import ./nix/hypodj-module.nix;
    in
    flake-utils.lib.eachDefaultSystem (system:
      let
        # hypodj is FSL-1.1-MIT (unfree in nixpkgs terms until each release turns MIT),
        # so the flake's own package set allows exactly its own two packages.
        pkgs = import nixpkgs {
          inherit system;
          config.allowUnfreePredicate = p:
            builtins.elem (nixpkgs.lib.getName p) [ "hypodj" "hypodj-clients" "hypodj-gtk" "hypodj-qt" "dj-sense" ];
        };

        # The released semver, read from the workspace manifest so the derivation
        # version tracks the tag and is bumped in exactly one place at release.
        cargoVersion = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;

        # DISPLAY-only build info baked into the runtime env of the wrapped bins,
        # so a nix-built binary (no .git in the sandbox) still shows its short
        # hash via `--version`. Mirrors the HYPODJ_BUILD_INFO grammar emitted by
        # the build.rs on source builds: `count=<N> hash=<short> dirty=<0|1>`.
        #
        # - biHash: bare short commit hash. self.dirtyShortRev carries a trailing
        #   "-dirty" suffix, so strip it - the dirty state is carried by biDirty.
        #   Parens are load-bearing: `or` binds looser than function application.
        # - biDirty: a clean tree exposes self.rev; a dirty one does not.
        # - anchor: optional released-commit revCount (nix/release-anchor.nix); it
        #   lets count= be commits-since-release. Omitted (no count=) when absent.
        anchor = if builtins.pathExists ./nix/release-anchor.nix then import ./nix/release-anchor.nix else null;
        biHash = self.shortRev or (nixpkgs.lib.removeSuffix "-dirty" (self.dirtyShortRev or ""));
        biDirty = !(self ? rev);
        biCount = if (self ? revCount) && anchor != null then self.revCount - anchor.revCount else null;
        buildInfo =
          if biHash == "" then
            ""
          else
            nixpkgs.lib.concatStringsSep " " (
              (nixpkgs.lib.optional (biCount != null && biCount >= 0) "count=${toString biCount}")
              ++ [ "hash=${biHash}" "dirty=${if biDirty then "1" else "0"}" ]
            );
        # The Qt prefix djq builds against (one qmake that sees qtdeclarative).
        qtEnv = pkgs.qt6.env "hypodj-qt" [ pkgs.qt6.qtdeclarative ];
        # The mpv the Nix packages link, built against a pipewire without
        # Bluetooth, so the Fraunhofer FDK AAC library (FDK-AAC licence, no patent
        # grant; non-free for the FSF and Debian) is in no closure. nixpkgs'
        # pipewire has no AAC codec option: fdk_aac comes only with bluezSupport,
        # the narrowest switch it exposes. Bluetooth codecs live in the user's
        # pipewire server, not in the client library mpv's ao=pipewire loads, so
        # Bluetooth output is unaffected (licence decision, 17 Dec 2026;
        # packaging/README.md).
        # openal-soft (an mpv dependency) links pipewire too, so it takes the
        # same pipewire.
        pipewireNoFdk = pkgs.pipewire.override { bluezSupport = false; };
        mpvNoFdk = pkgs.mpv-unwrapped.override {
          pipewire = pipewireNoFdk;
          openal-soft = pkgs.openal-soft.override { pipewire = pipewireNoFdk; };
        };
      in
      {
        packages.hypodj = pkgs.callPackage ./nix/package.nix {
          inherit buildInfo cargoVersion;
          mpv-unwrapped = mpvNoFdk;
          # songrec (on the daemon's wrapper PATH) reached fdk-aac through its
          # GTK interface (gtk4 -> gst-plugins-bad, which links fdk_aac with no
          # switch) and its full ffmpeg (SDL -> pipewire). The daemon runs only
          # `songrec recognize`, so build its command line alone: no gui
          # feature, ffmpeg-headless, the same pipewire as mpv.
          songrec = (pkgs.songrec.override {
            pipewire = pipewireNoFdk;
            ffmpeg = pkgs.ffmpeg-headless;
          }).overrideAttrs (old: {
            # The cargo* names: buildRustPackage maps buildFeatures to them at
            # call time, which overrideAttrs is too late for.
            cargoBuildNoDefaultFeatures = true;
            cargoBuildFeatures = [ "ffmpeg" "pulse" "pipewire" ];
            cargoCheckNoDefaultFeatures = true;
            cargoCheckFeatures = [ "ffmpeg" "pulse" "pipewire" ];
            nativeBuildInputs = builtins.filter (d: d != pkgs.wrapGAppsHook4) old.nativeBuildInputs
              # glib-compile-resources, which wrapGAppsHook4 used to bring.
              ++ [ pkgs.makeWrapper pkgs.glib.dev ];
            # gtk4 and libadwaita stay build inputs: the build script compiles
            # the GUI resources whatever the features. Without the gui feature
            # the binary does not link them, so they are not in the closure.
            preFixup = "";
            postFixup = (old.postFixup or "") + ''
              wrapProgram $out/bin/songrec --prefix PATH : ${pkgs.lib.makeBinPath [ pkgs.ffmpeg-headless ]}
            '';
          });
        };
        # The client bins (djc + dj + dj-gui) - libmpv-free, so a separate, lighter
        # derivation that a workstation can install without pulling mpv.
        packages.hypodj-clients = pkgs.callPackage ./nix/clients.nix {
          inherit buildInfo cargoVersion;
          mpv-unwrapped = mpvNoFdk;
        };
        # djg, the GNOME app: GTK4 + libadwaita over hypodj-client, no libmpv.
        packages.hypodj-gtk = pkgs.callPackage ./nix/gtk.nix { inherit buildInfo cargoVersion; };
        # djq, the Qt app: Qt 6 / QML (cxx-qt) over hypodj-client, no libmpv.
        packages.hypodj-qt = pkgs.callPackage ./nix/qt.nix { inherit buildInfo cargoVersion; };
        # The default local NL model for an `llm-llama` daemon (HYPODJ_NL_MODEL):
        # Qwen2.5-1.5B-Instruct Q4_K_M, the official Qwen GGUF, Apache-2.0, ~1.1 GB.
        # A fixed-output fetch, so the file is only downloaded when this is built.
        packages.nl-model = pkgs.fetchurl {
          name = "qwen2.5-1.5b-instruct-q4_k_m.gguf";
          url = "https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/resolve/main/qwen2.5-1.5b-instruct-q4_k_m.gguf";
          hash = "sha256-ahouttFWIr88loVyBjUbqX4a8Www16dO44lw5DTpQH4=";
        };
        # The MTG Essentia models (CC BY-NC-SA 4.0, personal use only); see
        # nix/mir-models.nix and docs/mir.md. Never part of the default build.
        packages.mir-models = pkgs.callPackage ./nix/mir-models.nix { };
        # The essentia-tensorflow Python env for the learned heads (upstream wheel,
        # ~290 MB, only fetched when built). See nix/essentia-tensorflow.nix.
        packages.mir-tf-python = pkgs.callPackage ./nix/essentia-tensorflow.nix { };
        # dj-sense's face model: SeetaFace frontal detector v1.0 as shipped by
        # rustface (BSD-2-Clause), 1.2 MB. Fixed-output fetch, pinned commit.
        packages.dj-sense-model = pkgs.fetchurl {
          name = "seeta_fd_frontal_v1.0.bin";
          url = "https://raw.githubusercontent.com/atomashpolskiy/rustface/fa3d5b5d576c91d1c8a099af381e0f0906a0d3a3/model/seeta_fd_frontal_v1.0.bin";
          hash = "sha256-xGGdBm7TXoTZqOhChgsN/1Z6ugy7E5iBB1U4dh2z/10=";
        };
        # dj-sense: head tempo-lock from a video file (sensing slice 1). No libmpv.
        packages.dj-sense = pkgs.callPackage ./nix/sense.nix {
          inherit cargoVersion;
          model = self.packages.${system}.dj-sense-model;
        };
        packages.default = self.packages.${system}.hypodj;

        # The NixOS module's feature wiring, by evaluation (nix/module-test.nix).
        checks.module = import ./nix/module-test.nix {
          inherit nixpkgs system;
          module = self.nixosModules.default;
          package = self.packages.${system}.hypodj;
        };

        # The pure parts of the TF helper (segment planning, pooling), no TensorFlow.
        # The guard's Rust tests run with the workspace tests in the devshell: the
        # package check phase is scoped to hypodj-core on purpose (nix/package.nix).
        checks.mir-tf-helper = pkgs.runCommand "mir-tf-helper-test" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          cd ${./tools/mir}
          python3 -B -m unittest test_mir_tf -v
          touch $out
        '';

        # The paid-bundle check over each package's whole runtime closure (store
        # path names; the packages' own check covers their files and direct
        # runtime inputs with licences). hypodj is NON-PAID, with the reason
        # nix/package.nix states; hypodj-clients is held to the paid rule.
        checks.licence-closure-hypodj = let p = self.packages.${system}.hypodj; in
          pkgs.runCommand "licence-closure-hypodj" {
            nativeBuildInputs = [ pkgs.python3 ];
            closure = pkgs.closureInfo { rootPaths = [ p ]; };
            # nixpkgs licence data for the closure: deny by default.
            licenceMap = pkgs.callPackage ./nix/licence-map.nix { } "hypodj-closure"
              ([ p pkgs.stdenv.cc.libc pkgs.stdenv.cc.cc.lib pkgs.bash ] ++ (p.passthru.runtimeRoots or [ ]));
          } ''
            python3 ${./packaging/scripts/third-party-licences.py} check \
              --exceptions ${./packaging/licence-exceptions.txt} \
              --closure $closure/store-paths --licence-map $licenceMap \
              --non-paid ${pkgs.lib.escapeShellArg p.passthru.nonPaidReason} ${p} > $out \
              || { cat $out; exit 1; }
            cat $out
          '';
        checks.licence-closure-hypodj-clients = let p = self.packages.${system}.hypodj-clients; in
          pkgs.runCommand "licence-closure-hypodj-clients" {
            nativeBuildInputs = [ pkgs.python3 ];
            closure = pkgs.closureInfo { rootPaths = [ p ]; };
            # nixpkgs licence data for the closure: deny by default.
            licenceMap = pkgs.callPackage ./nix/licence-map.nix { } "hypodj-clients-closure"
              ([ p pkgs.stdenv.cc.libc pkgs.stdenv.cc.cc.lib pkgs.bash ] ++ (p.passthru.runtimeRoots or [ ]));
          } ''
            python3 ${./packaging/scripts/third-party-licences.py} check \
              --exceptions ${./packaging/licence-exceptions.txt} \
              --closure $closure/store-paths --licence-map $licenceMap ${p} > $out || { cat $out; exit 1; }
            cat $out
          '';

        apps.hypodj = {
          type = "app";
          program = "${self.packages.${system}.hypodj}/bin/hypodj";
        };
        apps.djc = {
          type = "app";
          program = "${self.packages.${system}.hypodj-clients}/bin/djc";
        };
        apps.dj = {
          type = "app";
          program = "${self.packages.${system}.hypodj-clients}/bin/dj";
        };
        apps.dj-gui = {
          type = "app";
          program = "${self.packages.${system}.hypodj-clients}/bin/dj-gui";
        };
        apps.djg = {
          type = "app";
          program = "${self.packages.${system}.hypodj-gtk}/bin/djg";
        };
        apps.djq = {
          type = "app";
          program = "${self.packages.${system}.hypodj-qt}/bin/djq";
        };
        apps.dj-sense = {
          type = "app";
          program = "${self.packages.${system}.dj-sense}/bin/dj-sense";
        };
        apps.default = self.apps.${system}.dj;
        # A throwaway local Navidrome with a small Creative Commons library, for
        # screenshots, journeys and CI (docs/testing/test-navidrome.md). The same
        # script as scripts/test-navidrome.sh, with its tools pinned by this flake.
        apps.test-navidrome = {
          type = "app";
          program = "${pkgs.writeShellApplication {
            name = "test-navidrome";
            runtimeInputs = [ pkgs.navidrome pkgs.ffmpeg-headless pkgs.curl pkgs.coreutils pkgs.gnugrep pkgs.gawk pkgs.findutils ]
              ++ pkgs.lib.optional pkgs.stdenv.isLinux pkgs.util-linux;
            runtimeEnv.TEST_NAVIDROME_ASSETS = "${./scripts/test-library}";
            text = builtins.readFile ./scripts/test-navidrome.sh;
          }}/bin/test-navidrome";
        };

        devShells.default = pkgs.mkShell {
          # Rust toolchain + pkg-config + the audio system lib (libmpv).
          # Reproducible: the build finds mpv via pkg-config here.
          nativeBuildInputs = [
            pkgs.rustc
            pkgs.cargo
            pkgs.pkg-config
            pkgs.rust-analyzer
            pkgs.clippy
            # The daemon's own runtime tools (see nix/package.nix). Not a convenience:
            # the exactness of the songrec sample and the tape's re-cut are ffmpeg
            # behaviours, and a test that cannot run them proves nothing about the
            # formats his stations actually serve. Same derivation the wrapper puts on
            # the daemon's PATH, so the devshell and production agree.
            pkgs.ffmpeg-headless
            # The opt-in local model runtime (hypodj-nl feature `llm-llama`):
            # llama-cpp-sys-2 compiles llama.cpp with cmake and generates its FFI
            # with bindgen. bindgenHook exports LIBCLANG_PATH plus the libc/C++
            # include flags bindgen needs. Build-time only: the default build and
            # both packages never compile llama.cpp.
            pkgs.cmake
            pkgs.rustPlatform.bindgenHook
            # djq (crates/hypodj-qt): cxx-qt-build finds Qt through ONE `qmake -query`
            # prefix, so qmake comes from a qt6.env holding qtdeclarative next to
            # qtbase (nixpkgs splits them). See nix/qt.nix.
            qtEnv
          ];
          buildInputs = [
            # provides libmpv + mpv.pc for libmpv2 (Phase 1); the foundation is
            # link-light and does not yet depend on it, but the devshell ships it
            # so adding the dep in Phase 1 is a one-line change that will link.
            pkgs.mpv-unwrapped
            # djg (crates/hypodj-gtk): GTK4 + libadwaita, found through pkg-config.
            pkgs.gtk4
            pkgs.libadwaita
            # djq: QtQuick links libGLX / libOpenGL (glvnd), which qt6.env does not carry.
            pkgs.libGL
            # NOTE: no openssl. opensubsonic 0.3 pulls reqwest 0.13 with
            # default-features=false + "rustls" (verified in its Cargo.toml), so
            # TLS is aws-lc-rs/rustls, not OpenSSL. Adding openssl here would be a
            # devshell input that nothing actually links against.
          ];
          # Honor the hard build cap: never saturate the machine.
          CARGO_BUILD_JOBS = "2";
          PKG_CONFIG_PATH = "${pkgs.mpv-unwrapped.dev}/lib/pkgconfig";
          QMAKE = "${qtEnv}/bin/qmake";
          # dj-sense finds its face model here (tests skip without it).
          DJ_SENSE_MODEL = "${self.packages.${system}.dj-sense-model}";
          # A devshell-built djq finds its QML imports and platform plugins here
          # (the package gets them from wrapQtAppsHook instead).
          QML_IMPORT_PATH = "${qtEnv}/lib/qt-6/qml";
          QT_PLUGIN_PATH = "${qtEnv}/lib/qt-6/plugins";
        };
      })
    // {
      # System-independent outputs: the two modules + the overlay.
      overlays.default = import ./nix/overlay.nix;

      nixosModules.default = mkHypodjModule { flavor = "nixos"; };
      homeManagerModules.default = mkHypodjModule { flavor = "home-manager"; };
    };
}
