#!/bin/bash
# Roto2FC AMD Linux: installs in ~/.local/share/Roto2FC and ~/.config/Roto2FC. It never writes to PengVIn's folders.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
version=0.1
root=${ROTO2FC_HOME:-$HOME/.local/share/Roto2FC}
theirs_data=${XDG_DATA_HOME:-$HOME/.local/share}/PengVIn
theirs_config=${XDG_CONFIG_HOME:-$HOME/.config}/PengVIn/config.toml
apps=${XDG_DATA_HOME:-$HOME/.local/share}/applications

if [[ ${1:-} == --uninstall ]]; then
  echo "This deletes $root, with the saves made in Roto2FC. PengVIn is not touched."
  read -rp "Type yes to go on: " answer
  [[ $answer == yes ]] || exit 1
  rm -rf -- "$root"
  rm -f -- "$apps/roto2fc.desktop" "$HOME/.local/bin/roto2fc"
  exit 0
fi

grep -qw avx2 /proc/cpuinfo || { echo "Roto2FC needs a CPU with AVX2." >&2; exit 1; }
data=$root/share/PengVIn
config=$root/config/PengVIn
mkdir -p "$data/versions/roto2fc-$version" "$config" "$root/state" "$root/cache" "$apps" "$HOME/.local/bin"
install -m755 "$here/pengvin" "$data/versions/roto2fc-$version/pengvin"
cp "$here"/{LICENSE,THIRD-PARTY.md,README.md} "$data/versions/roto2fc-$version/"
ln -sfn "versions/roto2fc-$version" "$data/current"

if [[ ! -e $config/config.toml ]]; then
  game=${ROTO2FC_GAME:-}
  [[ -n $game || ! -r $theirs_config ]] || game=$(sed -n 's/^game *= *"\(.*\)"$/\1/p' "$theirs_config" | head -1)
  if [[ -n $game ]]; then
    printf 'game = "%s"\n' "$game" >"$config/config.toml"
    echo "Game folder: $game"
  else
    echo "Game folder not found: choose it in the launcher."
  fi
fi

if [[ ! -e $data/saves && -d $theirs_data/saves ]]; then
  cp -r "$theirs_data/saves" "$data/saves"
  echo "Your PengVIn saves were copied; the originals stay as they were."
fi

cat >"$root/roto2fc" <<RUN
#!/bin/bash
export XDG_DATA_HOME="$root/share" XDG_CONFIG_HOME="$root/config" XDG_STATE_HOME="$root/state" XDG_CACHE_HOME="$root/cache"
[ \$# -gt 0 ] || set -- gui
exec "$data/current/pengvin" "\$@"
RUN
chmod +x "$root/roto2fc"
ln -sfn "$root/roto2fc" "$HOME/.local/bin/roto2fc"
cat >"$apps/roto2fc.desktop" <<DESK
[Desktop Entry]
Type=Application
Name=Roto2FC AMD Linux
Comment=Unofficial build based on PengVIn
Exec="$root/roto2fc"
Icon=applications-games
Categories=Game;
DESK
echo "Done. Open Roto2FC AMD Linux from the menu, or run: roto2fc"
