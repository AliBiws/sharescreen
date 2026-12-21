#!/usr/bin/env bash
# System packages needed to build ShareScreen on Debian/Ubuntu.
set -euo pipefail
SUDO=$([ "$(id -u)" -eq 0 ] && echo "" || echo sudo)
$SUDO apt-get update
$SUDO apt-get install -y --no-install-recommends \
  build-essential pkg-config clang curl file \
  libxcb1-dev libxrandr-dev libdbus-1-dev libpipewire-0.3-dev \
  libwayland-dev libegl1-mesa-dev libgbm-dev libxkbcommon-dev
