#!/usr/bin/env bash
set -euo pipefail

echo "==> Checking Ankimon Friends Backend dev prerequisites..."

# 1. Check / install Rust toolchain
if ! command -v cargo >/dev/null 2>&1; then
  echo "Rust (cargo) not found."
  read -r -p "Install Rust via rustup now? [y/N] " ans
  if [[ "${ans,,}" == "y" ]]; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
    # shellcheck disable=SC1091
    source "$HOME/.cargo/env"
  else
    echo "Install Rust from https://rustup.rs and re-run this script."
    exit 1
  fi
fi

if command -v rustup >/dev/null 2>&1; then
  echo "==> Ensuring rustfmt and clippy components are installed..."
  rustup component add rustfmt clippy
fi

# 2. Check Docker & Docker Compose plugin
if ! command -v docker >/dev/null 2>&1; then
  echo ""
  echo "ERROR: Docker is not installed."
  case "$(uname -s)" in
    Linux)
      echo "  Ubuntu/Debian: curl -fsSL https://get.docker.com | sh && sudo usermod -aG docker \$USER"
      echo "  Arch/CachyOS:  sudo pacman -S docker docker-compose && sudo systemctl enable --now docker && sudo usermod -aG docker \$USER"
      echo "  Fedora:        sudo dnf install docker-cli docker-compose && sudo systemctl enable --now docker"
      echo "  (Log out and back in after adding yourself to the docker group.)"
      ;;
    Darwin)
      echo "  macOS: brew install --cask docker  (or install OrbStack / Colima)"
      ;;
    *)
      echo "  Install Docker Desktop from https://docs.docker.com/get-docker/"
      ;;
  esac
  exit 1
fi

if ! docker compose version >/dev/null 2>&1; then
  echo "ERROR: 'docker compose' plugin not found. Install docker-compose-plugin."
  exit 1
fi

if ! docker info >/dev/null 2>&1; then
  echo "ERROR: Docker daemon is not running (or your user lacks permission to access /var/run/docker.sock)."
  exit 1
fi

chmod +x scripts/test.sh

echo ""
echo "All prerequisites ready! Run the full local test suite with:"
echo "  ./scripts/test.sh"
