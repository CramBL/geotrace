#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."

command=${1:?usage: dev-image.sh reference|build|publish TARGET [IMAGE]}
target=${2:?missing image target (rust-dev or sdk-dev)}

case "$target" in
    rust-dev) repo="ghcr.io/crambl/geotrace-dev" ;;
    sdk-dev) repo="ghcr.io/crambl/geotrace-sdk-dev" ;;
    *) echo "Unknown dev image target: $target" >&2; exit 1 ;;
esac

inputs=(Dockerfile rust-toolchain.toml scripts/ci/install-mold.sh scripts/ci/dev-image.sh)
channel=$(sed -n 's/^channel = "\([^"[:space:]]*\)"$/\1/p' rust-toolchain.toml)
test -n "$channel"
digest=$(printf '%s\0' "${inputs[@]}" | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -c1-12)
reference="$repo:rust-$channel-$digest"

if [[ $command == reference ]]; then
    printf '%s\n' "$reference"
    exit 0
fi

case "$command" in
    build|publish) ;;
    *) echo "Unknown command: $command" >&2; exit 1 ;;
esac

image=${3:-$reference}
context=$(mktemp -d)
trap 'rm -rf "$context"' EXIT
cp --parents "${inputs[@]}" "$context"

docker build --platform linux/amd64 --provenance=false --sbom=false \
    --target "$target" --file "$context/Dockerfile" \
    --build-arg "SOURCE_REVISION=$(git rev-parse HEAD)" \
    --tag "$image" "$context"

size=$(docker image inspect --format '{{.Size}}' "$image")
printf 'Dev image (%s): %s\nImage size: %s bytes\nCompiler: %s\n' "$target" "$image" "$size" "$channel"

if [[ $command == publish ]]; then
    docker push "$image"
    summary=$(printf 'Published image (%s): %s\nCompiler: %s\n' "$target" "$image" "$channel")
    printf '%s\n' "$summary"
    if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
        printf '%s\n' "$summary" >> "$GITHUB_STEP_SUMMARY"
    fi
fi
