#!/usr/bin/env bash
# Cross-compile a static, soft-float binary for the Onion Omega2/Omega2+ inside Docker, so the
# host needs no cross toolchain. See scripts/Dockerfile.omega for why it's built this way.
# Output: dist/clime-monitor
set -euo pipefail

cd "$(dirname "$0")/.."

TARGET=mipsel-unknown-linux-musl
IMAGE=clime-monitor-omega-build

docker build -q -t "$IMAGE" -f scripts/Dockerfile.omega scripts >/dev/null

docker run --rm \
  -v "$PWD":/src \
  -v clime-monitor-cargo-registry:/usr/local/cargo/registry \
  -v clime-monitor-cargo-git:/usr/local/cargo/git \
  -w /src \
  -e CARGO_TARGET_DIR=/src/target/omega \
  "$IMAGE" \
  sh -euc '
    cargo zigbuild --release --locked --target '"$TARGET"' -Zbuild-std=std,panic_abort "$@"
    bin=target/omega/'"$TARGET"'/release/clime-monitor
    # Guard against hard-float code sneaking in: it would crash on the MT7688.
    readelf -A "$bin" | grep -q "FP ABI: Soft float" || { echo "error: binary is not soft-float" >&2; exit 1; }
    if objdump -d "$bin" | grep -qE "\s(lwc1|swc1|ldc1|sdc1|mtc1|mfc1|add\.[sd]|mul\.[sd]|div\.[sd]|cvt\.)\s"; then
      echo "error: binary contains FPU instructions" >&2; exit 1
    fi
  ' sh "$@"

mkdir -p dist
cp "target/omega/$TARGET/release/clime-monitor" dist/clime-monitor
file dist/clime-monitor 2>/dev/null || true
ls -lh dist/clime-monitor
