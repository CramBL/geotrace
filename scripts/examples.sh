#!/usr/bin/env bash
# Usage: examples.sh [FIXTURE_DIR]
# The examples that generate committed fixtures write them to FIXTURE_DIR, or over the committed files without it.
set -euo pipefail

for example in sdk/rust/geotrace-sdk/examples/*.rs; do
    name=$(basename "$example" .rs)
    echo "── ${name} ──"
    case $name in
        demo_trip | gold_dataset) cargo run -p geotrace-sdk --example "${name}" -- "$@" ;;
        *) cargo run -p geotrace-sdk --example "${name}" ;;
    esac
done
