#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."

command=${1:?usage: cross-image.sh reference|target|build|publish FAMILY [IMAGE]}
family=${2:?missing image family}
case "$family" in armv7) ;; *) echo "Unknown cross image: $family" >&2; exit 1 ;; esac

catalog() {
    awk -v table="[$1]" -v key="$2" '
        /^\[/ { selected = ($0 == table) }
        selected && $1 == key && $2 == "=" { sub(/^[^=]*= /, ""); gsub(/"/, ""); print }
    ' "$3"
}

target=$(catalog "images.$family" target ci/images.toml)
parent=$(catalog "images.$family.build" parent ci/images.toml)
platform=$(catalog "images.$family.build" platform ci/images.toml)
reference=$(catalog "target.$target" image Cross.toml)
test "$target" = "armv7-unknown-linux-gnueabihf" && test -n "$parent" && test "$platform" = linux/amd64 && test -n "$reference"
read -ra inputs <<< "$(catalog "images.$family.build" inputs ci/images.toml | tr -d '[],')"
test "${#inputs[@]}" -gt 0

if [[ $command == target ]]; then
    printf '%s\n' "$target"
    exit 0
fi
if [[ $command == reference ]]; then
    printf '%s\n' "$reference"
    exit 0
fi

case "$command" in
    build|publish)
        image=${3:-$reference}
        context=$(mktemp -d)
        trap 'rm -rf "$context"' EXIT
        cp --parents "${inputs[@]}" "$context"
        docker pull --platform "$platform" "$parent"
        docker image inspect --format '{{json .Config}}' "$parent" | jq --raw-output '
            (.Env // [] | .[] | capture("^(?<key>[^=]+)=(?<value>.*)$") |
                "ENV \(.key)=\(.value | tojson)"),
            (.Labels // {} | to_entries[] | "LABEL \(.key | tojson)=\(.value | tojson)"),
            (if .Cmd then "CMD \(.Cmd | tojson)" else empty end)
        ' > "$context/parent-config"
        sed "/^FROM scratch$/r $context/parent-config" docker/ci/cross/Dockerfile \
            > "$context/docker/ci/cross/Dockerfile"
        docker build --platform "$platform" --provenance=false --sbom=false \
            --file "$context/docker/ci/cross/Dockerfile" \
            --build-arg "BASE_IMAGE=$parent" \
            --build-arg "SOURCE_REVISION=$(git rev-parse HEAD)" \
            --tag "$image" "$context"
        if [[ $command == publish ]]; then
            docker push "$image"
            summary=$(printf 'Published cross image: %s\n' "$image")
            printf '%s\n' "$summary"
            if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
                printf '%s\n' "$summary" >> "$GITHUB_STEP_SUMMARY"
            fi
        fi
        ;;
    *) echo "Unknown command: $command" >&2; exit 1 ;;
esac
