#!/usr/bin/env bash
# arming: ci — released producer, checksum verified before execution.
set -euo pipefail
cd "$(dirname "$0")/.."
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT
release=quipu-ai-v0.19.15
asset=quipu-$release-x86_64-unknown-linux-gnu
python3 scripts/fetch-pinned-ci-asset.py \
  --url "https://github.com/intigraph/quipu/releases/download/$release/$asset.tar.gz" \
  --sha256 92c947943f449f5d5486bf7cea38441032443e091353c5aaf70b22fe30cb97cd \
  --output "$fixture/release.tar.gz"
printf '%s  %s\n' 92c947943f449f5d5486bf7cea38441032443e091353c5aaf70b22fe30cb97cd "$fixture/release.tar.gz" | sha256sum --check --status
tar -xzf "$fixture/release.tar.gz" -C "$fixture" "$asset/quipu"
export SEEDS_TEST_QUIPU_MINI="$fixture/$asset/quipu"
cargo test --locked --test e2e_mini_two_agents -- --ignored --nocapture
