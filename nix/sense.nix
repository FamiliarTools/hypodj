{ lib
, rustPlatform
, makeWrapper
, ffmpeg-headless
, model
, cargoVersion ? "0.1.0"
}:

# dj-sense: does the head move with the beat? Reads a video FILE (ffmpeg decodes
# it), finds the face with rustface, scores tempo lock. Pure Rust plus ffmpeg at
# runtime; never links libmpv, never opens a device.
rustPlatform.buildRustPackage {
  pname = "dj-sense";
  version = cargoVersion;

  src = lib.cleanSource ../.;
  # The lock carries one git dependency, spirivia-infer-client (hypodj-nl's
  # optional `llm-gpud` wire contract), from the private gitea repo. The sandbox
  # cannot reach it over ssh, so it is fetched at EVAL time by builtins.fetchGit
  # with the locked rev, under the evaluating user's ssh (root's known_hosts pins
  # gitea.gui.wf for the flake inputs already). A lock always lists optional
  # deps, so every package from this lock needs it, feature on or off.
  cargoLock = {
    lockFile = ../Cargo.lock;
    allowBuiltinFetchGit = true;
  };

  nativeBuildInputs = [ makeWrapper ];
  cargoBuildFlags = [ "--bin" "dj-sense" ];

  # The estimator table plus the end-to-end synthetic-video test, which needs
  # ffmpeg and the model - both provided here, so the sandbox runs it rather than
  # skipping.
  doCheck = true;
  cargoTestFlags = [ "-p" "hypodj-sense" ];
  nativeCheckInputs = [ ffmpeg-headless ];
  DJ_SENSE_MODEL = "${model}";

  postInstall = ''
    wrapProgram $out/bin/dj-sense \
      --set-default DJ_SENSE_MODEL ${model} \
      --set-default DJ_SENSE_FFMPEG ${lib.getExe ffmpeg-headless}
  '';

  meta = {
    description = "dj-sense: head tempo-lock from a video file (HypoDJ sensing, slice 1)";
    mainProgram = "dj-sense";
    license = lib.licenses.fsl11Mit;
  };
}
