#!/bin/sh
set -eu

REPO="lucas-maes/tinytrack"
INSTALL_DIR="${TINYTRACK_INSTALL_DIR:-$HOME/.local/bin}"

say() { printf '%s\n' "$*"; }
err() { printf 'error: %s\n' "$*" >&2; exit 1; }

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || err "required command not found: $1"
}

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Darwin) os_part="apple-darwin" ;;
    Linux)  os_part="unknown-linux-gnu" ;;
    *)      err "unsupported OS: $os" ;;
  esac
  case "$arch" in
    arm64|aarch64) arch_part="aarch64" ;;
    x86_64|amd64)  arch_part="x86_64" ;;
    *)             err "unsupported architecture: $arch" ;;
  esac
  printf '%s-%s' "$arch_part" "$os_part"
}

install_from_release() {
  target="$1"
  asset="tinytrack-${target}.tar.gz"
  api_url="https://api.github.com/repos/${REPO}/releases/latest"

  json="$(curl -fsSL -H 'Accept: application/vnd.github+json' -H 'User-Agent: tinytrack-installer' "$api_url" 2>/dev/null || true)"
  [ -n "$json" ] || return 1

  dl_url="$(printf '%s' "$json" | tr ',' '\n' | sed -n "s/.*\"browser_download_url\"[[:space:]]*:[[:space:]]*\"\([^\"]*${asset}\)\".*/\1/p" | head -n 1)"
  [ -n "$dl_url" ] || return 1

  need_cmd tar
  tmp_dir="$(mktemp -d)"
  trap 'rm -rf "$tmp_dir"' EXIT INT TERM

  say "Downloading ${asset}..."
  curl -fsSL "$dl_url" -o "${tmp_dir}/${asset}"
  tar -xzf "${tmp_dir}/${asset}" -C "$tmp_dir"

  mkdir -p "$INSTALL_DIR"
  for bin in tinytrack tt; do
    if [ -f "${tmp_dir}/${bin}" ]; then
      cp "${tmp_dir}/${bin}" "${INSTALL_DIR}/${bin}"
      chmod +x "${INSTALL_DIR}/${bin}"
    fi
  done

  if [ ! -x "${INSTALL_DIR}/tt" ] && [ -x "${INSTALL_DIR}/tinytrack" ]; then
    cp "${INSTALL_DIR}/tinytrack" "${INSTALL_DIR}/tt"
    chmod +x "${INSTALL_DIR}/tt"
  fi
  [ -x "${INSTALL_DIR}/tinytrack" ] || return 1
  return 0
}

install_from_cargo() {
  if command -v cargo >/dev/null 2>&1; then
    say "Installing tinytrack..."
    err_log="$(mktemp)"
    if cargo install --quiet --git "https://github.com/${REPO}" --force >/dev/null 2>"$err_log"; then
      rm -f "$err_log"
      INSTALL_DIR="${CARGO_HOME:-$HOME/.cargo}/bin"
      return 0
    fi
    last_err="$(tail -n 5 "$err_log" 2>/dev/null || true)"
    rm -f "$err_log"
    err "cargo install failed: ${last_err}"
  fi
  say "No prebuilt release found for ${TARGET}, and cargo is not installed."
  say "Install Rust in one line, then re-run:"
  say "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
  exit 1
}

need_cmd curl
TARGET="$(detect_target)"

if ! install_from_release "$TARGET"; then
  install_from_cargo
fi

case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    say ""
    say "Add ${INSTALL_DIR} to your PATH:"
    say "  export PATH=\"${INSTALL_DIR}:\$PATH\""
    ;;
esac

say "✓ Installed tinytrack & tt! Run: tt"
