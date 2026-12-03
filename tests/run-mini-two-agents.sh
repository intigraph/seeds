#!/usr/bin/env bash
# arming: ci — released producer, checksum verified before execution.
set -euo pipefail
cd "$(dirname "$0")/.."
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT
release=quipu-quipu-ai-v0.19.10-x86_64-unknown-linux-gnu
python3 scripts/fetch-pinned-ci-asset.py \
  --url "https://github.com/scbrown/quipu/releases/download/quipu-ai-v0.19.10/$release.tar.gz" \
  --sha256 36318daebd1a296108a77625c0821aafb2fba23ab5006b190bf1e170239271dc \
  --output "$fixture/release.tar.gz"
printf '%s  %s\n' 36318daebd1a296108a77625c0821aafb2fba23ab5006b190bf1e170239271dc "$fixture/release.tar.gz" | sha256sum --check --status
tar -xzf "$fixture/release.tar.gz" -C "$fixture" "$release/quipu"
export SEEDS_TEST_QUIPU_MINI="$fixture/$release/quipu"
cargo test --locked --test e2e_mini_two_agents -- --ignored --nocapture --skip edited_carried_declaration_must_refuse_admission --skip carried_shape_drift_must_refuse_admission
