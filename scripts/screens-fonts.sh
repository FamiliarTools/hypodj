# Sourced by the *-screens.sh scripts: one PINNED font set written to
# "$TMP/fonts.conf", so a capture is the same on every host and never a host
# fallback glyph (an unpinned djg run drew "i" as a dotless one). Adwaita Sans is
# the GNOME UI face, Noto Sans Symbols 2 carries the transport glyphs (U+23EE..),
# DejaVu Sans Mono is the terminal face. Built from the same nixpkgs as the
# caller's nix-shell shebang; nothing outside these packages is visible.
fontpkg() { nix-build '<nixpkgs>' -A "$1" --no-out-link; }
cat >"$TMP/fonts.conf" <<EOFC
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <dir>$(fontpkg adwaita-fonts)/share/fonts</dir>
  <dir>$(fontpkg noto-fonts)/share/fonts</dir>
  <dir>$(fontpkg dejavu_fonts)/share/fonts</dir>
  <cachedir>$TMP/fc-cache</cachedir>
  <!-- Any family not installed here (Cantarell, a Qt default) becomes the UI face. -->
  <match target="pattern"><edit name="family" mode="append_last"><string>sans-serif</string></edit></match>
  <match target="pattern"><test name="family"><string>sans-serif</string></test>
    <edit name="family" mode="prepend" binding="strong"><string>Adwaita Sans</string><string>Noto Sans Symbols 2</string></edit></match>
  <match target="pattern"><test name="family"><string>monospace</string></test>
    <edit name="family" mode="prepend" binding="strong"><string>DejaVu Sans Mono</string><string>Noto Sans Symbols 2</string></edit></match>
</fontconfig>
EOFC
