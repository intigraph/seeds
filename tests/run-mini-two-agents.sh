#!/usr/bin/env bash
# arming: ci — released producer, checksum verified before execution.
set -euo pipefail
cd "$(dirname "$0")/.."
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT
release=nightly-47529576985-671c7f541263292edfb378e11712c4d6ef1eb2cf
python3 scripts/fetch-pinned-ci-asset.py \
  --url "https://github.com/intigraph/quipu/releases/download/$release/quipu-nightly-linux-x86_64.tar.gz" \
  --sha256 d2f8e84aef58ccb22565c8bc0e5c0832baf98e307f2d301d7c06acbe9bfb69f8 \
  --output "$fixture/release.tar.gz"
printf '%s  %s\n' d2f8e84aef58ccb22565c8bc0e5c0832baf98e307f2d301d7c06acbe9bfb69f8 "$fixture/release.tar.gz" | sha256sum --check --status
tar -xzf "$fixture/release.tar.gz" -C "$fixture" ./quipu
export SEEDS_TEST_QUIPU_MINI="$fixture/quipu"
cargo test --locked --test e2e_mini_two_agents -- --ignored --nocapture
