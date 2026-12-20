# ONE shared module definition for both NixOS and Home-Manager.
#
# Called as `(import ./hypodj-module.nix) { flavor = "nixos" | "home-manager"; }`
# which yields an ordinary `{ config, lib, pkgs, ... }` module. Every option and
# the config.toml rendering are shared; `flavor` only selects the systemd schema
# (system service vs user service) and which hardening is emitted.
#
# SECRETS: the Navidrome password never enters the Nix store. The store holds
# only a template config.toml whose [server] table carries the literal
# placeholder `password = "@HYPODJ_PASSWORD@"`. A pre-start render step reads the
# real password from passwordFile / passwordCommand, TOML-escapes it, substitutes
# the placeholder, and writes the final config to a 0600 tmpfs RuntimeDirectory
# file. Plaintext only ever lives in tmpfs at runtime and in the (sops-managed)
# passwordFile outside the store.
{ flavor }:

{ config, lib, pkgs, ... }:

let
  inherit (lib) mkOption mkEnableOption mkIf types literalExpression;

  cfg = config.services.hypodj;

  isNixos = flavor == "nixos";

  tomlFormat = pkgs.formats.toml { };

  # The placeholder the render step replaces at runtime. Chosen so it round-trips
  # through pkgs.formats.toml as an ordinary basic-string value inside [server].
  passwordPlaceholder = "@HYPODJ_PASSWORD@";

  # Base (non-secret) attrs. `password` is present ONLY as the placeholder so the
  # generated template is a COMPLETE, parseable config for the daemon's required
  # `password` field - the runtime render just swaps the placeholder for the real
  # value in-place. url/username/client_name are non-secret and live here too.
  baseSettings = {
    server = {
      url = cfg.server.url;
      username = cfg.server.username;
      client_name = cfg.server.clientName;
      password = passwordPlaceholder;
    };
    mpd = {
      bind = cfg.mpd.bind;
    };
  };

  # Deep-merge the freeform `settings` escape hatch over the base. `settings`
  # cannot carry server.password (asserted below), so it can never leak plaintext
  # into the store-resident template.
  merged = lib.recursiveUpdate baseSettings cfg.settings;

  # The template lands in /nix/store. Safe: it contains only the placeholder, no
  # real password. Both flavors reference this same file.
  templateFile = tomlFormat.generate "hypodj-config-template.toml" merged;

  # The systemd credential name staged by LoadCredential (both flavors when a
  # passwordFile is set). systemd copies passwordFile into a per-service tmpfs
  # readable by the service uid at $CREDENTIALS_DIRECTORY/<name>.
  credentialName = "hypodj-password";

  # How the render step obtains the plaintext password on stdin of `pw=$(...)`.
  #  - passwordCommand: run it directly in ExecStartPre. NOTE: this runs with the
  #    SERVICE's privileges/sandbox (DynamicUser, ProtectHome=true on NixOS), so
  #    it must not need to read anything the hardened service cannot reach. Use
  #    passwordFile (LoadCredential) for sops secrets that live under the user's
  #    home or are root-owned.
  #  - passwordFile: read from the systemd credential directory. LoadCredential
  #    stages the file into a tmpfs the service uid can read, which works with
  #    DynamicUser + ProtectHome=true (NixOS) and with a user service (HM) whose
  #    manager supports credentials. This sidesteps the
  #    DynamicUser/ProtectHome-cannot-read-the-sops-secret trap entirely.
  #    Fallback (HM without credential support): read passwordFile directly - the
  #    user service runs as the file's owner so that is fine.
  useLoadCredential = cfg.server.passwordFile != null;

  passwordSource =
    if cfg.server.passwordCommand != null then
      lib.escapeShellArgs cfg.server.passwordCommand
    else
      # Prefer the LoadCredential-staged copy; on a user manager without
      # credential support, $CREDENTIALS_DIRECTORY is unset and we fall back to
      # reading the passwordFile path directly.
      ''cat "''${CREDENTIALS_DIRECTORY:-}/${credentialName}" 2>/dev/null || cat ${lib.escapeShellArg (toString cfg.server.passwordFile)}'';

  # Shared render script. Reads the password, TOML-escapes it (backslash then
  # double-quote - the only two metacharacters that break a TOML basic string;
  # a real newline in a password would still be invalid TOML and is rejected),
  # substitutes the placeholder, writes the final config under umask 077.
  #
  # RUNTIME_CONFIG is passed in by the unit (differs per flavor: /run/hypodj vs
  # %t/hypodj), never hardcoded here. The password is never echoed or logged.
  renderScript = pkgs.writeShellApplication {
    name = "hypodj-render-config";
    text = ''
      umask 077
      if [ -z "''${RUNTIME_CONFIG:-}" ]; then
        echo "hypodj-render-config: RUNTIME_CONFIG not set" >&2
        exit 1
      fi

      pw="$(${passwordSource})"

      case "$pw" in
        *$'\n'*)
          echo "hypodj-render-config: password contains a newline; not TOML-safe" >&2
          exit 1
          ;;
      esac

      # TOML basic-string escaping: backslash FIRST, then double-quote. These are
      # the only two metacharacters that break a TOML basic string (newline is
      # rejected above).
      esc="$pw"
      esc="''${esc//\\/\\\\}"
      esc="''${esc//\"/\\\"}"

      # Splice the escaped password in by literal prefix/suffix concatenation.
      # NOT sed (would re-interpret \" and &) and NOT ''${var//pat/repl} (bash 5.2+
      # treats a literal & in the replacement as the matched text). The placeholder
      # occurs exactly once, so prefix = everything before it, suffix = everything
      # after; printf glues prefix + esc + suffix with zero metacharacter magic.
      template="$(cat ${templateFile})"
      prefix="''${template%%${passwordPlaceholder}*}"
      suffix="''${template#*${passwordPlaceholder}}"
      if [ "$prefix" = "$template" ]; then
        echo "hypodj-render-config: placeholder ${passwordPlaceholder} not found in template" >&2
        exit 1
      fi
      printf '%s%s%s\n' "$prefix" "$esc" "$suffix" > "$RUNTIME_CONFIG"
    '';
  };

  # Field VALUES shared by both flavors. Each flavor assembles these into its OWN
  # systemd schema (NixOS lowercase serviceConfig/wantedBy; HM capital-case
  # Service/Unit/Install) - the two attrpath shapes are NOT interchangeable.
  execStartPre = "${renderScript}/bin/hypodj-render-config";
  execStart = ''${lib.getExe cfg.package} "$RUNTIME_CONFIG"'';
  # HYPODJ_AUDIO: "null" (default) keeps playback headless (ao=null); "device"
  # opens the real device. Default null so the service never grabs the speakers
  # while mopidy runs.
  audioEnv = "HYPODJ_AUDIO=${cfg.audio}";
  # HYPODJ_SIMILAR_ON: the opt-in for similar sources that send data off the
  # machine. Absent unless `similar.listenbrainz` is set, so by default nothing
  # about the playing song leaves the machine.
  similarEnv = lib.optional cfg.similar.listenbrainz "HYPODJ_SIMILAR_ON=listenbrainz";

  # egress: the NixOS system service runs with DynamicUser and ProtectHome, so it
  # cannot read any person's ~/.config/hypodj/egress.toml. Its consent file lives
  # in its own StateDirectory, rendered here from `egress.<id>` options and copied
  # in at every start (the configuration is the one place that decides it there).
  egressIds = [ "listenbrainz" "identify" "stations" "station-identity" ];
  egressText = (''
    # Managed by the NixOS module (services.hypodj.egress.<id>). Do not edit: the
    # next start of the service copies this file over it.
    schema = "hypodj.egress.v1"
  '' + lib.concatMapStrings (id: ''

    [path.${id}]
    enabled = ${lib.boolToString cfg.egress.${id}}
    at = "1970-01-01T00:00:00Z"
    by = "nixos"
  '') (lib.filter (id: cfg.egress.${id}) egressIds));
  egressFile = pkgs.writeText "hypodj-egress.toml" egressText;
  egressEnv = lib.optional isNixos "HYPODJ_EGRESS_DIR=/var/lib/hypodj/egress";
  egressInstall = "${pkgs.runtimeShell} -c ${lib.escapeShellArg ''
    install -d -m 0700 /var/lib/hypodj/egress
    install -m 0600 ${egressFile} /var/lib/hypodj/egress/egress.toml
  ''}";

  # Playback priority under host contention. CPUWeight, IOWeight and
  # IOScheduling* favour the daemon and its children (offline-mirror writes,
  # ffmpeg, songrec). MemoryLow/MemoryMin take effect on the system service, and
  # on a user service only where its ancestors (user.slice, the user manager unit)
  # also carry memory protection. Nice=-10 is harmless when unprivileged
  # (RLIMIT_NICE=0 leaves it at 0) and applies where granted.
  # Shared by both unit schemas: these keys are spelled the same in each.
  audioPriority = {
    Nice = -10;
    CPUWeight = 1000;
    IOWeight = 1000;
    IOSchedulingClass = "best-effort";
    IOSchedulingPriority = 0;
    MemoryLow = "512M";
    MemoryMin = "256M";
  };

  # ---- NixOS systemd.services.hypodj ----
  nixosService = {
    description = "hypodj MPD-to-OpenSubsonic daemon";
    wantedBy = [ "multi-user.target" ];
    after = [ "network-online.target" ];
    wants = [ "network-online.target" ];

    # RUNTIME_CONFIG resolves to the RuntimeDirectory (tmpfs, 0700, wiped on stop).
    environment = {
      RUNTIME_CONFIG = "/run/hypodj/config.toml";
    };

    serviceConfig = audioPriority // {
      # Foreground long-running process; no sd_notify -> Type=simple (default).
      Environment = [ audioEnv ] ++ similarEnv ++ egressEnv;
      ExecStartPre = [ execStartPre ] ++ lib.optional isNixos egressInstall;
      ExecStart = "${pkgs.runtimeShell} -c ${lib.escapeShellArg execStart}";

      RuntimeDirectory = "hypodj";
      RuntimeDirectoryMode = "0700";

      # SMOOTH-RESTART: a PERSISTENT state dir for the resume snapshot
      # (resume.toml). systemd sets $STATE_DIRECTORY to this and the daemon reads
      # it. With DynamicUser=true systemd backs it at /var/lib/private/hypodj and
      # exposes it as /var/lib/hypodj; ProtectSystem=strict already permits
      # StateDirectory writes. This is NOT the RuntimeDirectory (/run tmpfs is
      # wiped on stop, which would defeat SIGKILL resume).
      StateDirectory = "hypodj";
      StateDirectoryMode = "0700";

      # Give the graceful shutdown (persist -> sleep-fade-out -> exit 0) time to
      # run before SIGKILL: TimeoutStopSec must exceed the daemon's internal fade
      # budget (~10s) with margin. KillSignal is SIGTERM (explicit), which the
      # daemon traps to fade out.
      TimeoutStopSec = 15;
      KillSignal = "SIGTERM";

      Restart = "on-failure";
      RestartSec = 5;

      # LoadCredential makes passwordFile readable by the (Dynamic)User via a
      # per-service tmpfs, removing the ownership race with root-owned sops
      # secrets. Only used when reading from a file (passwordCommand renders on
      # its own).
      LoadCredential =
        lib.optional useLoadCredential
          "${credentialName}:${toString cfg.server.passwordFile}";

      # Hardening (NixOS-system only). DynamicUser + LoadCredential is the
      # idiomatic secrets-safe combination: no fixed user needed, and the sops
      # secret's ownership no longer matters.
      DynamicUser = true;
      ProtectSystem = "strict";
      ProtectHome = true;
      PrivateTmp = true;
      NoNewPrivileges = true;
      # Loopback bind (6600) + outbound HTTPS to the OpenSubsonic server.
      RestrictAddressFamilies = [ "AF_INET" "AF_INET6" ];
      # NOT set: MemoryDenyWriteExecute (would break libmpv codec paths).
    };
  };

  # ---- Home-Manager systemd.user.services.hypodj ----
  # RAW unit-file schema: capital-case Unit / Service / Install.
  hmService = {
    Unit = {
      Description = "hypodj MPD-to-OpenSubsonic daemon";
      # No network-online.target: it is not reliably satisfiable in the user
      # manager and can wedge the unit. A cold network no longer needs covering
      # here either: the daemon's startup greet WARNS instead of exiting, so it
      # binds MPD and restores its queue with the music server unreachable.
      # Restart=on-failure below therefore covers real crashes only - it is no
      # longer doubling as a network wait (it never was a good one: the old
      # `ping().await?` exit meant a sleeping server crash-looped the unit every
      # RestartSec without ever serving a client).
    };
    Service = audioPriority // {
      # Type=simple (default): foreground process, no sd_notify.
      Environment = [ audioEnv "RUNTIME_CONFIG=%t/hypodj/config.toml" ] ++ similarEnv;
      ExecStartPre = execStartPre;
      ExecStart = "${pkgs.runtimeShell} -c ${lib.escapeShellArg execStart}";
      RuntimeDirectory = "hypodj";
      RuntimeDirectoryMode = "0700";
      # SMOOTH-RESTART: persistent state dir for the resume snapshot. The user
      # manager sets $STATE_DIRECTORY to %S/hypodj (~/.local/state/hypodj); the
      # daemon reads it. NOT the RuntimeDirectory (tmpfs, wiped on stop).
      StateDirectory = "hypodj";
      # Let the graceful shutdown (persist -> sleep-fade-out -> exit 0) finish
      # before SIGKILL; must exceed the internal fade budget (~10s) with margin.
      TimeoutStopSec = 15;
      KillSignal = "SIGTERM";
      Restart = "on-failure";
      RestartSec = 5;
      # LoadCredential is honored by recent user systemd; it stages passwordFile
      # into $CREDENTIALS_DIRECTORY the render step reads. On an older user
      # manager without credential support the variable is simply unset and the
      # render step falls back to reading passwordFile directly (the user service
      # runs as the file's owner, so that is safe).
    } // lib.optionalAttrs useLoadCredential {
      LoadCredential = "${credentialName}:${toString cfg.server.passwordFile}";
    } // {
      # NO DynamicUser/ProtectSystem/RestrictAddressFamilies here: those are
      # system-service-only and break user-service activation.
    };
    Install = {
      WantedBy = [ "default.target" ];
    };
  };

  # ---- the audio-feature batch (services.hypodj.features) ----
  # hypodj-mir as a low-priority oneshot on a timer. Two sources: the offline
  # mirror (a single machine, `--store`), or the whole library on the music
  # server itself (`source.library`, `--library`). It only READS audio and only
  # WRITES the features dir, which the daemon re-reads when its mtime moves.
  fcfg = cfg.features;
  # "3G" / "512M" / "4096K" / "100" as bytes; null for anything else (a decimal,
  # a percentage, `infinity`), where the size assertions simply do not apply.
  memBytes = s:
    let m = builtins.match "([0-9]+)([KMGkmg]?)" s;
    in if m == null then null
       else
         let n = lib.toIntBase10 (builtins.elemAt m 0);
             u = lib.toLower (builtins.elemAt m 1);
         in n * (if u == "k" then 1024 else if u == "m" then 1048576 else if u == "g" then 1073741824 else 1);
  lib' = fcfg.source.library;
  isLibrary = lib' != null;
  pullOn = fcfg.pull.url != null;
  # Same resolution as the daemon: `<state_dir>/store` and `<state_dir>/features`
  # unless the config overrides them. A NixOS library batch has no daemon beside
  # it, so it owns its own state dir (static user, below).
  stateDir = if isNixos then "/var/lib/hypodj" else "%S/hypodj";
  mirStateName = if isNixos && isLibrary then "hypodj-mir" else "hypodj";
  storeDir =
    if fcfg.storeDir != null then fcfg.storeDir
    else cfg.settings.store.dir or "${stateDir}/store";
  featuresDir =
    if fcfg.outDir != null then fcfg.outDir
    else if isNixos && isLibrary then "/var/lib/hypodj-mir/features"
    else cfg.settings.features.dir or "${stateDir}/features";
  # The library password reaches the batch as a systemd credential (a per-unit
  # tmpfs copy), never argv or the store; hypodj-mir reads the file and never
  # prints it.
  mirCredential = "hypodj-mir-password";
  sourceArgs =
    if isLibrary then
      [ "--library" lib'.musicDir "--subsonic-url" lib'.url
        "--subsonic-user" lib'.username
        "--password-file" "%d/${mirCredential}" ]
    else
      [ "--store" storeDir ];
  mirArgs =
    [ "${cfg.package}/bin/hypodj-mir" ] ++ sourceArgs ++ [ "--out" featuresDir
      "--jobs" (toString fcfg.jobs)
      "--worker-memory" fcfg.workerMemory
      "--max-track-seconds" (toString fcfg.maxTrackSeconds) ]
    ++ lib.optionals fcfg.models [
      "--models" "${fcfg.modelsPackage}"
      "--tf-python" "${fcfg.tfPython}/bin/python3"
      "--tf-script" "${cfg.package}/share/hypodj/mir_tf.py"
    ];
  # A unit's ExecStart is split by systemd, not a shell; %S/%d must stay unquoted
  # for the specifier to expand, and none of these paths carry spaces.
  mirExec = lib.concatStringsSep " " mirArgs;
  # Resource bounds shared by both flavors (field VALUES, assembled per schema).
  mirResources = {
    Type = "oneshot";
    ExecStart = mirExec;
    Nice = 19;
    IOSchedulingClass = "idle";
    CPUSchedulingPolicy = "idle";
    CPUQuota = fcfg.cpuQuota;
    MemoryHigh = fcfg.memoryHigh;
    MemoryMax = fcfg.memoryMax;
    # A worker the kernel kills inside this cgroup must cost that one track, not the
    # whole batch (systemd's default, `stop`, would end the unit).
    OOMPolicy = "continue";
  } // lib.optionalAttrs (fcfg.memorySwapMax != null) {
    MemorySwapMax = fcfg.memorySwapMax;
  } // {
    # The TF helper sizes its thread pool from the affinity mask; hypodj-mir
    # narrows it per worker, this caps the whole tree.
    Environment = [ "HYPODJ_AUDIO=null" ];
  } // lib.optionalAttrs isLibrary {
    LoadCredential = "${mirCredential}:${lib'.passwordFile}";
  };
  mirTimer = {
    OnCalendar = fcfg.schedule;
    # A laptop is often asleep at the scheduled time: catch up on wake.
    Persistent = true;
    RandomizedDelaySec = "15min";
  };
  mirDescription =
    if isLibrary then "hypodj-mir: measure audio features of the whole library"
    else "hypodj-mir: measure audio features of the offline mirror";

  # The Caddy route that publishes the features dir to the tailnet only. The
  # name may resolve only on the tailnet, but 443 is open on the LAN, so the
  # remote_ip guard is what makes "tailnet only" true. No loopback: nothing on
  # the server needs it, and it is the one address a future tunnel ingress
  # pointed at Caddy would arrive from.
  publishRoute = ''
    handle_path /hypodj-features/* {
      @offnet not remote_ip 100.64.0.0/10 fd7a:115c:a1e0::/48
      respond @offnet 403
      root * ${featuresDir}
      file_server browse
    }
  '';

  pullExec = lib.escapeShellArgs [ "${cfg.package}/bin/hypodj-mir" "pull" "--from" fcfg.pull.url "--out" featuresDir ];
  pullResources = {
    Type = "oneshot";
    # escapeShellArgs quotes; featuresDir may hold %S, which systemd expands
    # before the (non-shell) split, inside quotes too.
    ExecStart = pullExec;
    Nice = 19;
    IOSchedulingClass = "idle";
  };
  pullTimer = {
    OnCalendar = fcfg.pull.interval;
    OnStartupSec = "2min";
    Persistent = true;
    RandomizedDelaySec = "5min";
  };
  pullDescription = "hypodj-mir pull: mirror the music server's audio features";

in
{
  options.services.hypodj = {
    enable = mkEnableOption "hypodj MPD-to-OpenSubsonic daemon";

    package = mkOption {
      type = types.package;
      default = pkgs.hypodj;
      defaultText = literalExpression "pkgs.hypodj";
      description = ''
        The hypodj package to run. Defaults to `pkgs.hypodj`, provided by this
        flake's overlay (imported automatically by the NixOS module). On
        Home-Manager, either add `hypodj.overlays.default` to nixpkgs.overlays or
        set this explicitly to `hypodj.packages.<system>.default`.
      '';
    };

    server.url = mkOption {
      type = types.str;
      example = "https://navidrome.example.com";
      description = "Base URL of the OpenSubsonic/Navidrome server. Required, non-secret.";
    };

    server.username = mkOption {
      type = types.str;
      example = "guilherme";
      description = "Username for the OpenSubsonic server. Required, non-secret.";
    };

    server.passwordFile = mkOption {
      # types.str (NOT types.path): a path is used verbatim as a RUNTIME path.
      # types.path would coerce a literal path into the Nix store (copying the
      # secret in). A sops runtime path like
      # config.sops.secrets."hypodj/password".path is already a string and must
      # stay a string so it is never copied to the store.
      type = types.nullOr types.str;
      default = null;
      example = literalExpression ''config.sops.secrets."hypodj/password".path'';
      description = ''
        Path (as a string) to a file containing the Navidrome password, read at
        service start into a runtime-only config. sops-nix friendly. The password
        never enters the Nix store - pass a runtime path string (e.g.
        `config.sops.secrets."hypodj/password".path`), not a literal store path.
        Exactly one of passwordFile / passwordCommand must be set.
      '';
    };

    server.passwordCommand = mkOption {
      type = types.nullOr (types.listOf types.str);
      default = null;
      example = literalExpression ''[ "cat" "/run/secrets/hypodj" ]'';
      description = ''
        Alternative to passwordFile: a command whose stdout is the password, run
        at service start. Exactly one of passwordFile / passwordCommand must be
        set.
      '';
    };

    server.clientName = mkOption {
      type = types.str;
      default = "hypodj";
      description = "Client name reported to the server (OpenSubsonic `c` param).";
    };

    mpd.bind = mkOption {
      type = types.str;
      default = "127.0.0.1:6600";
      description = ''
        Address the MPD-protocol listener binds to. Default 127.0.0.1:6600, the
        standard MPD port.
      '';
    };

    audio = mkOption {
      type = types.enum [ "null" "device" ];
      default = "null";
      description = ''
        Audio output policy (maps to HYPODJ_AUDIO). "null" (default) keeps hypodj
        headless so it never grabs the speakers; "device" opens the real device.
      '';
    };

    similar.listenbrainz = mkOption {
      type = types.bool;
      default = false;
      example = true;
      description = ''
        Opt in to ListenBrainz as a "songs like this" source (maps to
        HYPODJ_SIMILAR_ON=listenbrainz). OFF by default: hypodj is local-first and
        sends nothing off the machine unless you ask. When on, and only when the
        Navidrome similar list and the local audio-embedding lookup both come up
        empty, the MusicBrainz ids of the playing recording and its artist (no
        account, no listening history) are sent to labs.api.listenbrainz.org over
        HTTPS, and the answer is cached under the state directory.
      '';
    };

    egress = lib.genAttrs egressIds (id: mkOption {
      type = types.bool;
      default = false;
      example = true;
      description = ''
        NixOS system service only: turn on the third-party path `${id}` for the
        daemon (see docs/design/egress.md). The system service runs with
        DynamicUser and ProtectHome, so it cannot read a person's consent file;
        this option renders its own, in the service's state directory, and the
        configuration is the one place that decides it. OFF by default. Ignored
        by the Home-Manager user service, which reads the person's own file.
      '';
    });

    searchProvider = {
      enable = mkEnableOption ''
        the GNOME Shell search provider (type "next song", "louder" or an album
        name in Activities). Independent of `enable`: it is a client of whatever
        daemon HYPODJ_HOST/HYPODJ_PORT point at (default 127.0.0.1:6600), and is
        started on demand by D-Bus activation, so no service unit is needed
      '';
      package = mkOption {
        type = types.package;
        default = pkgs.hypodj-clients;
        defaultText = literalExpression "pkgs.hypodj-clients";
        description = ''
          The package carrying `dj-search-provider` and its registration files
          (share/gnome-shell/search-providers, share/applications,
          share/dbus-1/services).
        '';
      };
    };

    features = {
      enable = mkEnableOption ''
        the audio-feature batch: `hypodj-mir` over the offline mirror (or, with
        `source.library`, the whole library) into the features dir, on a timer, at
        idle priority. Independent of `enable`: a music server runs it with no
        daemon. Over the mirror it runs only on AC power. It never touches audio
        output (docs/mir.md)
      '';
      schedule = mkOption {
        type = types.str;
        default = "*-*-* 03:30:00";
        example = "hourly";
        description = "systemd OnCalendar for the batch timer (Persistent, so a missed run catches up on wake).";
      };
      models = mkOption {
        type = types.bool;
        default = false;
        description = ''
          Also run the learned heads (voice/instrumental, relaxed, danceability,
          DEAM arousal/valence, the discogs-effnet embedding). Pulls
          `modelsPackage` (MTG models, CC BY-NC-SA 4.0: personal, non-commercial
          use only) and `tfPython` (the upstream essentia-tensorflow wheel,
          about 290 MB). Off = the classic extractor only (bpm, key, beats,
          loudness), no model, no TensorFlow.
        '';
      };
      modelsPackage = mkOption {
        type = types.package;
        # callPackage'd here rather than read from the overlay, so the default
        # resolves on Home-Manager too (where the overlay is not wired).
        default = pkgs.callPackage ./mir-models.nix { };
        defaultText = literalExpression "hypodj.packages.<system>.mir-models";
        description = "The pinned MTG model files (the flake's `.#mir-models`).";
      };
      tfPython = mkOption {
        type = types.package;
        default = pkgs.callPackage ./essentia-tensorflow.nix { };
        defaultText = literalExpression "hypodj.packages.<system>.mir-tf-python";
        description = "A Python env with `essentia-tensorflow` (the flake's `.#mir-tf-python`).";
      };
      jobs = mkOption {
        type = types.ints.between 1 4;
        default = 2;
        description = ''
          Worker ceiling. hypodj-mir admits each worker by measured headroom
          (free cores, MemAvailable) before every track, so this is only the cap.
        '';
      };
      workerMemory = mkOption {
        type = types.strMatching "[1-9][0-9]*([.][0-9]+)?[KMGkmg]?";
        default = "3G";
        example = "2G";
        description = ''
          Hard memory budget per analysis worker (resident set plus swap, e.g.
          `3G`). hypodj-mir polls each child and kills it, recording a
          `<id>.fail` so the track is not retried every night, the moment it
          passes this. It is also what admission assumes per worker. A TF worker
          The classic extractor measured 0.8 MiB per second of audio (2.9 GiB for an
          hour); the TF helper 1.1 GiB plus 0.2 MiB per second. 3G takes everything
          up to `maxTrackSeconds` and fits well under a 5G unit.
          At least 64M (refused at start). For whole-number sizes it is asserted
          that this plus 512M of slack fits under `memoryMax`; the batch also admits
          only as many workers as the unit's cgroup has room for.
        '';
      };
      maxTrackSeconds = mkOption {
        type = types.ints.positive;
        default = 2700;
        description = ''
          The longest track (seconds) analysed at all; a longer one is recorded as
          `too_long` and skipped before any extractor loads it. The classic
          extractor costs about 0.8 MiB per second of audio against
          `workerMemory`, so raise this and `workerMemory` together (docs/mir.md).
          The learned heads read at most 7200 s of audio of any track, in evenly
          spaced segments.
        '';
      };
      cpuQuota = mkOption {
        type = types.str;
        default = "200%";
        description = "systemd CPUQuota for the whole batch tree (200% = two cores).";
      };
      memoryHigh = mkOption {
        type = types.str;
        default = "4G";
        description = "systemd MemoryHigh (reclaim pressure starts here). Keep it above `workerMemory`, or a worker is throttled before the batch's own cap can act.";
      };
      memorySwapMax = mkOption {
        type = types.nullOr types.str;
        default = null;
        example = "1G";
        description = "systemd MemorySwapMax for the batch. null leaves swap unlimited; set it so a worker the poll catches late cannot push gigabytes to swap.";
      };
      memoryMax = mkOption {
        type = types.str;
        default = "5G";
        description = "systemd MemoryMax (hard cap on the whole batch tree; at least `workerMemory`, the per-worker cap hypodj-mir itself enforces; it admits only as many workers as fit under this).";
      };
      storeDir = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "The offline mirror to read. Default: the daemon's `<state_dir>/store` (or `settings.store.dir`).";
      };
      outDir = mkOption {
        type = types.nullOr types.str;
        default = null;
        description = "Where to write the feature files. Default: the daemon's `<state_dir>/features` (or `settings.features.dir`); `/var/lib/hypodj-mir/features` for a NixOS library batch.";
      };
      source.library = mkOption {
        default = null;
        description = ''
          Analyse the WHOLE library on the music server instead of the offline
          mirror: song ids and fingerprints from the server's Subsonic API, bytes
          from `musicDir`. Needs no daemon on the host. On NixOS it runs as the
          static `hypodj-mir` user (group `music-services`), so `musicDir` must be
          readable by that group.
        '';
        type = types.nullOr (types.submodule {
          options = {
            musicDir = mkOption {
              type = types.str;
              example = "/mnt/storage/Music";
              description = "The server's music folder (Navidrome's MusicFolder).";
            };
            url = mkOption {
              type = types.str;
              default = "http://127.0.0.1:4533";
              description = "The Subsonic server, on loopback when it runs on the same host.";
            };
            username = mkOption {
              type = types.str;
              description = "Subsonic user to list the library as (read-only use).";
            };
            passwordFile = mkOption {
              # str, never path: a path would be copied into the store.
              type = types.str;
              description = "Runtime path of the password file (e.g. a sops secret). Passed as a systemd credential, never logged.";
            };
          };
        });
      };
      publish = {
        enable = mkEnableOption ''
          publishing the features dir read-only to the tailnet, as a
          `/hypodj-features/` route (Caddy `file_server browse`, whose JSON
          listing is what `pull` reads) on an existing Caddy virtual host. NixOS
          only. Every client outside 100.64.0.0/10 and fd7a:115c:a1e0::/48 gets 403
          (the MTG models are non-commercial: features are for his own devices)
        '';
        caddyHost = mkOption {
          type = types.str;
          example = "navidrome.example.com";
          description = "The `services.caddy.virtualHosts` entry to add the route to.";
        };
      };
      pull = {
        url = mkOption {
          type = types.nullOr types.str;
          default = null;
          example = "https://navidrome.example.com/hypodj-features/";
          description = ''
            Mirror a published features dir into this host's features dir instead
            of analysing locally (`hypodj-mir pull`). Fetches only files that
            changed, validates each before it lands, prunes ids the server no
            longer lists (only after a complete, non-empty listing), and exits 0
            touching nothing when the server is unreachable. Excludes
            `features.enable`: one writer per features dir.
          '';
        };
        interval = mkOption {
          type = types.str;
          default = "hourly";
          description = "systemd OnCalendar for the pull timer (also runs 2 min after start).";
        };
      };
    };

    settings = mkOption {
      type = types.attrsOf types.anything;
      default = { };
      description = ''
        Freeform escape hatch merged into the generated config.toml. Must NOT set
        server.password (that is injected at runtime from passwordFile /
        passwordCommand; setting it here is rejected to prevent leaking plaintext
        into the Nix store).
      '';
    };
  };

  config = lib.mkMerge [ (mkIf cfg.enable (
    {
      assertions = [
        {
          assertion =
            (cfg.server.passwordFile != null) != (cfg.server.passwordCommand != null);
          message =
            "services.hypodj: set exactly one of server.passwordFile or server.passwordCommand.";
        }
        {
          assertion = !(cfg.settings ? server && cfg.settings.server ? password);
          message =
            "services.hypodj.settings must not set server.password; the password is injected at runtime from passwordFile/passwordCommand and must never enter the Nix store.";
        }
        {
          assertion = cfg.server.url != "";
          message = "services.hypodj.server.url must be set.";
        }
        {
          assertion = cfg.server.username != "";
          message = "services.hypodj.server.username must be set.";
        }
      ];
    }
    # NixOS-only: wire the flake overlay so `pkgs.hypodj` resolves, and emit the
    # system service.
    // lib.optionalAttrs isNixos {
      nixpkgs.overlays = [ (import ./overlay.nix) ];
      systemd.services.hypodj = nixosService;
    }
    # Home-Manager-only: emit the user service.
    // lib.optionalAttrs (!isNixos) {
      systemd.user.services.hypodj = hmService;
    }
  ))
  # One writer per features dir: the local batch XOR the pull. Two writers is
  # the shared-state bug (each prunes what the other wrote).
  (mkIf (fcfg.enable || pullOn || fcfg.publish.enable) {
    assertions = [
      {
        # Admission honours memory.high too: a worker must fit under it.
        assertion = !fcfg.enable || memBytes fcfg.workerMemory == null || memBytes fcfg.memoryHigh == null
          || memBytes fcfg.workerMemory + 536870912 <= memBytes fcfg.memoryHigh;
        message = "services.hypodj.features: workerMemory (${fcfg.workerMemory}) plus 512M of slack must fit under memoryHigh (${fcfg.memoryHigh}), or no worker could ever start.";
      }
      {
        # The batch process and the page cache of the tracks it reads need room too.
        assertion = !fcfg.enable || memBytes fcfg.workerMemory == null || memBytes fcfg.memoryMax == null
          || memBytes fcfg.workerMemory + 536870912 <= memBytes fcfg.memoryMax;
        message = "services.hypodj.features: workerMemory (${fcfg.workerMemory}) plus 512M of slack must fit under memoryMax (${fcfg.memoryMax}), or no worker could ever start.";
      }
      {
        assertion = !(fcfg.enable && pullOn);
        message = "services.hypodj.features: enable (the local batch) and pull.url both write ${featuresDir}; set one.";
      }
      {
        assertion = !fcfg.publish.enable || (isNixos && fcfg.enable);
        message = "services.hypodj.features.publish needs the NixOS module and features.enable (it serves the batch's output).";
      }
    ];
  })
  # The feature batch: a oneshot service and its timer. Gated on features.enable
  # alone: a music server runs it with no daemon.
  (mkIf fcfg.enable (
    lib.optionalAttrs isNixos {
      # pkgs.hypodj for the package default when the daemon block did not wire it.
      nixpkgs.overlays = mkIf (!cfg.enable && !cfg.searchProvider.enable) [ (import ./overlay.nix) ];
      systemd.services.hypodj-mir = {
        description = mirDescription;
        # Over the mirror (a laptop) only on AC: a missed run waits for the next
        # tick (or Persistent catch-up). A library batch runs on a server.
        unitConfig = lib.optionalAttrs (!isLibrary) { ConditionACPower = true; }
          // lib.optionalAttrs isLibrary { RequiresMountsFor = lib'.musicDir; };
        after = lib.optionals isLibrary [ "navidrome.service" ];
        # A running batch can take hours: a switch must neither restart it nor
        # wait on the oneshot (the next timer tick picks up the new binary).
        restartIfChanged = false;
        serviceConfig = mirResources // {
          StateDirectory = mirStateName;
          ProtectSystem = "strict";
          ProtectHome = true;
          PrivateTmp = true;
          NoNewPrivileges = true;
        } // (if isLibrary then {
          # Static, so the published dir has a stable owner Caddy can be given
          # read access to; the host adds the group that can read musicDir.
          User = "hypodj-mir";
          Group = "hypodj-mir";
          StateDirectoryMode = "0750";
          # Files 0640, dirs 0750: group-readable for the publishing Caddy only.
          UMask = "0027";
          ReadOnlyPaths = [ lib'.musicDir ];
          RestrictAddressFamilies = [ "AF_INET" "AF_INET6" "AF_UNIX" ];
        } // lib.optionalAttrs (lib.hasPrefix "http://127.0.0.1" lib'.url || lib.hasPrefix "http://localhost" lib'.url) {
          # It only ever talks to the loopback Subsonic server.
          IPAddressAllow = "localhost";
          IPAddressDeny = "any";
        } else {
          # The same dynamic user as the daemon, so the state dir is shared.
          DynamicUser = true;
          User = "hypodj";
          StateDirectoryMode = "0700";
          PrivateNetwork = true;
        });
      };
      systemd.timers.hypodj-mir = {
        wantedBy = [ "timers.target" ];
        timerConfig = mirTimer;
      };
      users = mkIf isLibrary {
        users.hypodj-mir = {
          isSystemUser = true;
          group = "hypodj-mir";
          description = "hypodj-mir library feature batch";
        };
        groups.hypodj-mir = { };
      };
    }
    // lib.optionalAttrs (!isNixos) {
      systemd.user.services.hypodj-mir = {
        Unit = {
          Description = mirDescription;
          # sd-switch otherwise restarts a running batch on every switch and blocks
          # on the oneshot until home-manager activation times out (5 min); keep
          # the running one, the next timer tick picks up the new binary.
          X-SwitchMethod = "keep-old";
        } // lib.optionalAttrs (!isLibrary) { ConditionACPower = true; };
        Service = mirResources // {
          # %S/hypodj exists once the daemon ran; the batch creates `features/`.
          StateDirectory = "hypodj";
        };
      };
      systemd.user.timers.hypodj-mir = {
        Unit.Description = "Timer for hypodj-mir";
        Timer = mirTimer;
        Install.WantedBy = [ "timers.target" ];
      };
    }
  ))
  # Publish the batch's output to the tailnet through the host's Caddy.
  (mkIf (isNixos && fcfg.enable && fcfg.publish.enable) (lib.optionalAttrs isNixos {
    services.caddy.virtualHosts.${fcfg.publish.caddyHost}.extraConfig = publishRoute;
    # Caddy reads the 0750/0640 tree through the group, and only that tree.
    users.users.caddy.extraGroups = [ "hypodj-mir" ];
  }))
  # The pull: mirror the server's features into this host's features dir.
  (mkIf pullOn (
    lib.optionalAttrs isNixos {
      nixpkgs.overlays = mkIf (!cfg.enable && !cfg.searchProvider.enable && !fcfg.enable) [ (import ./overlay.nix) ];
      systemd.services.hypodj-features-pull = {
        description = pullDescription;
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        serviceConfig = pullResources // {
          DynamicUser = true;
          User = "hypodj";
          StateDirectory = "hypodj";
          StateDirectoryMode = "0700";
          ProtectSystem = "strict";
          ProtectHome = true;
          PrivateTmp = true;
          NoNewPrivileges = true;
        };
      };
      systemd.timers.hypodj-features-pull = {
        wantedBy = [ "timers.target" ];
        timerConfig = pullTimer;
      };
    }
    // lib.optionalAttrs (!isNixos) {
      systemd.user.services.hypodj-features-pull = {
        Unit.Description = pullDescription;
        Service = pullResources // { StateDirectory = "hypodj"; };
      };
      systemd.user.timers.hypodj-features-pull = {
        Unit.Description = "Timer for hypodj-mir pull";
        Timer = pullTimer;
        Install.WantedBy = [ "timers.target" ];
      };
    }
  ))
  # The GNOME search provider: the Shell finds the provider .ini and the .desktop
  # it names under XDG data dirs, and the session bus starts the service from its
  # activation file on the first search.
  (mkIf cfg.searchProvider.enable (
    let
      sp = cfg.searchProvider.package;
      busName = "tech.familiartools.HypoDJ.SearchProvider";
    in
    lib.optionalAttrs isNixos {
      nixpkgs.overlays = mkIf (!cfg.enable) [ (import ./overlay.nix) ];
      environment.systemPackages = [ sp ];
      environment.pathsToLink = [ "/share/gnome-shell/search-providers" ];
      services.dbus.packages = [ sp ];
    }
    // lib.optionalAttrs (!isNixos) {
      home.packages = [ sp ];
      # Linked into ~/.local/share as well, which the Shell and the session bus
      # always scan, rather than relying on the profile being on XDG_DATA_DIRS.
      xdg.dataFile."gnome-shell/search-providers/${busName}.ini".source =
        "${sp}/share/gnome-shell/search-providers/${busName}.ini";
      xdg.dataFile."dbus-1/services/${busName}.service".source =
        "${sp}/share/dbus-1/services/${busName}.service";
    }
  ))
  ];

}
