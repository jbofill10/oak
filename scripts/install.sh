#!/usr/bin/env bash
# Install Oak for the current user: ~/.local/bin/oak, a desktop entry, and an
# icon. On macOS: ~/Applications/Oak.app, and ~/.local/bin/oak linked to it.
#
#   scripts/install.sh                       build here, then install
#   scripts/install.sh --buildbox [<commit>] install the release the buildbox built
#
# --buildbox waits until the repo's Latest GitHub release, which the buildbox
# builds for each push to main, is of <commit> (default: origin/main) or a
# later commit, then downloads and installs it.
# Nothing is compiled here. OAK_BUILDBOX_WAIT is the most it waits, in seconds
# (default: 3600). The buildbox builds for Linux only.
set -euo pipefail
cd "$(dirname "$0")/.."

die() { echo "install: $*" >&2; exit 1; }

# install_daemon <binary>: oak-daemon, which the app installs on each host as
# that host's own daemon. Replaced in one step, like the app.
install_daemon() {
  local bin="$HOME/.local/bin"
  mkdir -p "$bin"
  install -m 755 "$1" "$bin/.oak-daemon.new"
  mv -f "$bin/.oak-daemon.new" "$bin/oak-daemon"
  echo "Installed $bin/oak-daemon"
}

# refresh_icons <theme directory>: make the icons just put there findable.
# GTK reads a theme directory that holds an icon-theme.cache from that cache
# alone, and takes the cache for current while it is no older than the
# directory itself, which a file added two levels down leaves as it was. Any
# program can leave such a cache, and every icon installed after it stays
# unseen. Touching the directory makes GTK set the cache aside and read the
# files; rebuilding the cache then makes it right again.
refresh_icons() {
  touch "$1"
  [ -f "$1/icon-theme.cache" ] || return 0
  local tool
  for tool in gtk-update-icon-cache gtk4-update-icon-cache; do
    if command -v "$tool" >/dev/null; then
      "$tool" -q -t -f "$1" || true
      return 0
    fi
  done
}

# install_files <binary> <icon.png> [<icon.svg>]
install_files() {
  local bin="$HOME/.local/bin" apps="$HOME/.local/share/applications"
  local theme="$HOME/.local/share/icons/hicolor"
  mkdir -p "$bin" "$apps" "$theme/128x128/apps"
  # Replace the binary in one step, so an Oak that is running keeps its own.
  install -m 755 "$1" "$bin/.oak.new"
  mv -f "$bin/.oak.new" "$bin/oak"
  install -m 644 "$2" "$theme/128x128/apps/oak.png"
  # The drawing itself, sharp at every size; the PNG is for what cannot read it.
  if [ -n "${3:-}" ]; then
    mkdir -p "$theme/scalable/apps"
    install -m 644 "$3" "$theme/scalable/apps/oak.svg"
  fi
  refresh_icons "$theme"
  cat > "$apps/oak.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Oak
Comment=Session and worktree manager for agent harnesses
Exec=$bin/oak
Icon=oak
Categories=Development;
StartupWMClass=oak
Terminal=false
DESKTOP
  echo "Installed $bin/oak"
}

# install_app <Oak.app>: macOS.
install_app() {
  local apps="$HOME/Applications" bin="$HOME/.local/bin" exe
  mkdir -p "$apps" "$bin"
  # Copy beside the old bundle and swap; an Oak that is running keeps its open files.
  rm -rf "$apps/.Oak.app.new"
  ditto "$1" "$apps/.Oak.app.new"
  rm -rf "$apps/Oak.app"
  mv "$apps/.Oak.app.new" "$apps/Oak.app"
  exe=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$apps/Oak.app/Contents/Info.plist")
  ln -sfn "$apps/Oak.app/Contents/MacOS/$exe" "$bin/oak"
  echo "Installed $apps/Oak.app"
}

build_here() {
  if ! command -v cargo >/dev/null; then
    # rustup keeps toolchains here even when ~/.cargo/bin is not on PATH.
    for dir in "$HOME"/.cargo/bin "$HOME"/.rustup/toolchains/*/bin; do
      [ -x "$dir/cargo" ] && PATH="$dir:$PATH" && break
    done
  fi
  command -v cargo >/dev/null || die "cargo not found. Install Rust first: https://rustup.rs"

  [ -d node_modules ] || npm install
  if [ "$(uname -s)" = Darwin ]; then
    # src-tauri/tauri.macos.conf.json makes this bundle Oak.app.
    npx tauri build --bundles app
    install_app src-tauri/target/release/bundle/macos/Oak.app
  else
    npx tauri build --no-bundle
    install_files src-tauri/target/release/oak src-tauri/icons/128x128.png icon.svg
    # The daemon for hosts is static, so it needs Rust's musl target.
    local musl=x86_64-unknown-linux-musl
    if [ "$(uname -m)" = x86_64 ] && rustup target list --installed 2>/dev/null | grep -qx "$musl"; then
      cargo build --release --no-default-features --target "$musl" --bin oak --manifest-path src-tauri/Cargo.toml
      install_daemon "src-tauri/target/$musl/release/oak"
    else
      echo "Not built: oak-daemon, which moving Oak's daemon to a host needs (rustup target add $musl)."
    fi
  fi
}

# The buildbox publishes one release per commit of main, build-<first 12 of the
# commit>, holding the files of the Dockerfile's /release (oak, oak-daemon,
# oak.png, oak.svg) and SHA256SUMS, and marks the newest one Latest. Its
# targetCommitish is the commit.
# Contract: the buildbox README, "Release contract".

# The commit of the Latest release, or nothing.
latest_commit() {
  gh release view --json targetCommitish --jq .targetCommitish 2>/dev/null | grep -xE '[0-9a-f]{40}' || true
}

# Whether $1 is $2 or comes before it on main. Fetches when $2 is unknown here.
reaches() {
  git cat-file -e "$2^{commit}" 2>/dev/null || git fetch -q origin main 2>/dev/null || true
  git merge-base --is-ancestor "$1" "$2" 2>/dev/null
}

# retry <command...>: up to 3 tries, 10s apart, for calls that a flaky network breaks.
retry() {
  local n
  for n in 1 2 3; do
    "$@" && return 0
    [ "$n" = 3 ] || sleep 10
  done
  return 1
}

from_buildbox() {
  [ "$(uname -s)" = Linux ] || die "the buildbox builds Oak for Linux only; run scripts/install.sh to build here"
  retry git fetch -q origin main || die "could not fetch origin main"
  local target
  target=$(git rev-parse --verify -q "${1:-origin/main}^{commit}") || die "no such commit: ${1:-origin/main}"
  reaches "$target" origin/main || die "${target:0:9} is not on origin/main, so the buildbox never builds it"

  local wait=${OAK_BUILDBOX_WAIT:-3600} start=$SECONDS released='' said='' seen=''
  while :; do
    released=$(latest_commit)
    if [ -n "$released" ] && reaches "$target" "$released"; then break; fi
    # Stop early when the build of this commit failed. A cancelled run was
    # replaced by a later push, whose release also carries this commit.
    local runs failed
    # When gh cannot reach GitHub, that says nothing about whether a build started.
    if runs=$(gh run list --commit "$target" --limit 10 \
      --json status,conclusion,url --jq '.[] | "\(.status) \(.conclusion) \(.url)"' 2>/dev/null); then
      [ -z "$runs" ] || seen=1
    else
      runs='' seen=1
    fi
    failed=$(grep -E '^completed (failure|timed_out|startup_failure) ' <<<"$runs" | head -1 || true)
    [ -z "$failed" ] || die "the buildbox's build of ${target:0:9} failed: ${failed##* }"
    if [ -z "$said" ]; then
      echo "Waiting for the buildbox's release of ${target:0:9}; Latest is of ${released:-no commit}."
      local first=${runs%%$'\n'*}
      [ -z "$first" ] || echo "  ${first##* }"
      said=1
    fi
    if [ -z "$seen" ] && [ $((SECONDS - start)) -ge 180 ]; then
      die "no build has started for ${target:0:9} in 3 minutes: is the runner buildbox-oak online on the buildbox? (scripts/install.sh builds here)"
    fi
    [ $((SECONDS - start)) -lt "$wait" ] || die "no release of ${target:0:9} after ${wait}s"
    sleep 15
  done

  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  local dir=$tmp/release tag=build-${released:0:12}
  mkdir -p "$dir"
  retry gh release download "$tag" --dir "$dir" --clobber || die "could not download release $tag; run again"
  (cd "$dir" && sha256sum -c --quiet SHA256SUMS) || die "release $tag does not match its SHA256SUMS"
  chmod +x "$dir/oak"
  # Built on Debian: check every library it links resolves on this system.
  if ldd "$dir/oak" | grep -q 'not found'; then
    ldd "$dir/oak" | grep 'not found' >&2
    die "the buildbox's binary needs libraries this system lacks; build here with scripts/install.sh"
  fi
  # Releases before the icon was redrawn have no oak.svg.
  local svg=''
  [ ! -f "$dir/oak.svg" ] || svg=$dir/oak.svg
  install_files "$dir/oak" "$dir/oak.png" "$svg"
  # Releases before the daemon could move have none.
  if [ -f "$dir/oak-daemon" ]; then install_daemon "$dir/oak-daemon"; fi
  echo "Oak $(git log -1 --format='%h %s' "$released")"
}

case ${1:-} in
  "") build_here ;;
  --buildbox) from_buildbox "${2:-}" ;;
  -h | --help) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//' ;;
  *) die "unknown option: $1 (see --help)" ;;
esac
