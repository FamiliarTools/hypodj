# Evaluation test of the NixOS module's feature wiring (`nix build
# .#checks.<system>.module`). Pure evaluation, nothing is built or run: each case
# evaluates a minimal NixOS system and the check fails at EVAL time when a claim
# does not hold.
{ nixpkgs, system, module, package }:

let
  inherit (nixpkgs) lib;
  eval = cfg: (lib.nixosSystem {
    modules = [
      module
      {
        nixpkgs.hostPlatform = system;
        boot.loader.grub.enable = false;
        fileSystems."/" = { device = "none"; fsType = "tmpfs"; };
        system.stateVersion = "25.05";
        services.hypodj.package = package;
      }
      cfg
    ];
  }).config;
  failing = c: map (a: a.message) (lib.filter (a: !a.assertion) c.assertions);
  expect = name: ok: if ok then name else throw "module test failed: ${name}";

  # The local batch and the pull both write one features dir: refused.
  twoWriters = eval {
    services.hypodj.features = { enable = true; pull.url = "https://music.example/hypodj-features/"; };
  };
  # The laptop shape: the pull alone, no batch unit.
  pullOnly = eval {
    services.hypodj.features.pull.url = "https://music.example/hypodj-features/";
  };
  # The server shape: a library batch with no daemon, published through Caddy.
  server = eval {
    services.caddy.enable = true;
    services.caddy.virtualHosts."music.example".extraConfig = "reverse_proxy http://127.0.0.1:4533";
    services.hypodj.features = {
      enable = true;
      source.library = { musicDir = "/srv/music"; username = "u"; passwordFile = "/run/secrets/pw"; };
      publish = { enable = true; caddyHost = "music.example"; };
    };
  };
  mir = server.systemd.services.hypodj-mir.serviceConfig;
  route = server.services.caddy.virtualHosts."music.example".extraConfig;

  # The daemon, with and without the ListenBrainz opt-in. Off by default.
  daemonBase = {
    services.hypodj = {
      enable = true;
      server = { url = "https://music.example"; username = "u"; passwordFile = "/run/secrets/pw"; };
    };
  };
  daemonDefault = eval daemonBase;
  daemonOptIn = eval (lib.recursiveUpdate daemonBase { services.hypodj.similar.listenbrainz = true; });
  daemonEnv = c: c.systemd.services.hypodj.serviceConfig.Environment;

  egressOn = eval (lib.recursiveUpdate daemonBase { services.hypodj.egress.stations = true; });

  daemonSvc = daemonDefault.systemd.services.hypodj.serviceConfig;

  checks = [
    (expect "the system daemon keeps its audio priority and memory protection"
      (daemonSvc.Nice == -10 && daemonSvc.CPUWeight == 1000 && daemonSvc.IOWeight == 1000
        && daemonSvc.IOSchedulingClass == "best-effort" && daemonSvc.IOSchedulingPriority == 0
        && daemonSvc.MemoryLow == "512M" && daemonSvc.MemoryMin == "256M"))
    (expect "the system daemon reads its own consent dir in its state directory"
      (lib.elem "HYPODJ_EGRESS_DIR=/var/lib/hypodj/egress" (daemonEnv daemonDefault)))
    (expect "the system daemon installs its consent file at start"
      (lib.hasInfix "/var/lib/hypodj/egress/egress.toml"
        (lib.concatStringsSep "\n" (lib.toList daemonDefault.systemd.services.hypodj.serviceConfig.ExecStartPre))))
    (expect "egress.stations is off by default"
      (!(daemonDefault.services.hypodj.egress.stations)))
    (expect "egress.stations can be turned on"
      (egressOn.services.hypodj.egress.stations))
    (expect "ListenBrainz is off by default" (!(daemonDefault.services.hypodj.similar.listenbrainz)))
    (expect "default daemon env carries no similar opt-in"
      (!(lib.any (lib.hasPrefix "HYPODJ_SIMILAR_ON") (daemonEnv daemonDefault))))
    (expect "the opt-in sets HYPODJ_SIMILAR_ON=listenbrainz"
      (lib.elem "HYPODJ_SIMILAR_ON=listenbrainz" (daemonEnv daemonOptIn)))
    (expect "the batch passes a per-worker memory budget and a track cap by default"
      (lib.hasInfix "--worker-memory 3G --max-track-seconds 2700" mir.ExecStart))
    (expect "the memory budget and track cap are configurable"
      (lib.hasInfix "--worker-memory 2G --max-track-seconds 3600"
        (eval { services.hypodj.features = { enable = true; workerMemory = "2G"; maxTrackSeconds = 3600; }; })
          .systemd.services.hypodj-mir.serviceConfig.ExecStart))
    (expect "a worker budget above memoryMax is refused"
      (lib.any (m: lib.hasInfix "workerMemory" m)
        (failing (eval { services.hypodj.features = { enable = true; workerMemory = "8G"; memoryMax = "4G"; }; }))))
    (expect "the default budget fits the default unit"
      (failing (eval { services.hypodj.features.enable = true; }) == [ ]))
    (expect "a worker budget above memoryHigh is refused too"
      (lib.any (m: lib.hasInfix "memoryHigh" m)
        (failing (eval { services.hypodj.features = { enable = true; workerMemory = "4G"; memoryMax = "6G"; }; }))))
    (expect "the unit survives a worker the kernel kills"
      (mir.OOMPolicy == "continue"))
    (expect "two writers are refused"
      (lib.any (m: lib.hasInfix "both write" m) (failing twoWriters)))
    (expect "pull alone passes" (failing pullOnly == [ ]))
    (expect "pull alone has a pull unit and no batch"
      (pullOnly.systemd.services ? hypodj-features-pull && !(pullOnly.systemd.services ? hypodj-mir)
        && !(pullOnly.systemd.services ? hypodj)))
    (expect "server passes" (failing server == [ ]))
    (expect "server batch runs without a daemon" (!(server.systemd.services ? hypodj)))
    (expect "server batch is the static user, not on AC"
      (mir.User == "hypodj-mir" && !(mir ? DynamicUser)
        && !(server.systemd.services.hypodj-mir.unitConfig ? ConditionACPower)))
    (expect "server batch reads the library through a credential"
      (lib.hasInfix "--library /srv/music" mir.ExecStart
        && lib.hasInfix "--password-file %d/hypodj-mir-password" mir.ExecStart
        && mir.LoadCredential == "hypodj-mir-password:/run/secrets/pw"
        && !(lib.hasInfix "/run/secrets/pw" mir.ExecStart)))
    (expect "the route is tailnet-only and the proxy stays"
      (lib.hasInfix "@offnet not remote_ip 100.64.0.0/10 fd7a:115c:a1e0::/48" route
        && lib.hasInfix "respond @offnet 403" route
        && lib.hasInfix "root * /var/lib/hypodj-mir/features" route
        && lib.hasInfix "reverse_proxy http://127.0.0.1:4533" route))
    (expect "caddy may read the published dir" (lib.elem "hypodj-mir" server.users.users.caddy.extraGroups))
  ];
in
nixpkgs.legacyPackages.${system}.runCommand "hypodj-module-test" { } ''
  printf '%s\n' ${lib.escapeShellArgs checks} > $out
''
