#!/usr/bin/env bash
# arming: ci — released producer, checksum verified before execution.
set -euo pipefail
cd "$(dirname "$0")/.."
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT
release=quipu-ai-v0.19.18
asset=quipu-$release-x86_64-unknown-linux-gnu
python3 scripts/fetch-pinned-ci-asset.py \
  --url "https://github.com/intigraph/quipu/releases/download/$release/$asset.tar.gz" \
  --sha256 750d624019f2d80927443420c14d9382526da15442a2a1251659bde03d9c00c1 \
  --output "$fixture/release.tar.gz" \
  ${PINNED_CI_ASSET_CACHE:+--cache-dir "$PINNED_CI_ASSET_CACHE"}
printf '%s  %s\n' 750d624019f2d80927443420c14d9382526da15442a2a1251659bde03d9c00c1 "$fixture/release.tar.gz" | sha256sum --check --status
tar -xzf "$fixture/release.tar.gz" -C "$fixture" "$asset/quipu"
export SEEDS_TEST_QUIPU_MINI="$fixture/$asset/quipu"
cargo test --locked --test e2e_mini_two_agents -- --ignored --nocapture
