let pkgs = import <nixpkgs> {}; in
pkgs.stdenv.mkDerivation {
  pname = "llama-cpp-cpu"; version = "1.1.1";
  src = pkgs.fetchFromGitHub { owner = "ggml-org"; repo = "llama.cpp"; rev = "v1.1.1"; hash = "sha256-TbaztJwADE4M3BsdAQ/tz44UuzHWDRU6uWZWInzjgLw="; };
  nativeBuildInputs = [ pkgs.cmake pkgs.pkg-config pkgs.git ];
  buildInputs = [ pkgs.openssl pkgs.curl ];
  env.NIX_ENFORCE_NO_NATIVE = "0";
  cmakeFlags = [ "-DLLAMA_BUILD_TESTS=OFF" "-DLLAMA_BUILD_WEBUI=OFF" "-DGGML_NATIVE=ON" "-DLLAMA_BUILD_EXAMPLES=ON" "-DLLAMA_BUILD_SERVER=ON" ];
}
