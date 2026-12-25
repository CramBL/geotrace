#!/usr/bin/env bash
set -euo pipefail

: "${CI_IMAGE:?missing selected CI image}"
: "${RUNNER_TEMP:?missing runner temporary directory}"

if [[ $# -eq 0 ]]; then
    echo "usage: run-in-image.sh COMMAND [ARGS...]" >&2
    exit 1
fi

for variable in RUSTFLAGS CARGO_ENCODED_RUSTFLAGS; do
    if [[ -v $variable ]]; then
        echo "$variable overrides the target linker flags" >&2
        exit 1
    fi
done

mkdir -p "$RUNNER_TEMP/ci-image-home" "$RUNNER_TEMP/ci-image-tmp"

docker_args=(
    --rm --init --sig-proxy=true --user "$(id -u):$(id -g)"
    --mount "type=bind,src=$PWD,dst=$PWD" --workdir "$PWD"
    --mount "type=bind,src=$RUNNER_TEMP,dst=$RUNNER_TEMP"
    --env "HOME=$RUNNER_TEMP/ci-image-home"
    --env "TMPDIR=$RUNNER_TEMP/ci-image-tmp"
)

if [[ -n "${CARGO_HOME:-}" ]]; then
    mkdir -p "$CARGO_HOME"
    cargo_home=$(cd "$CARGO_HOME" && pwd)
    docker_args+=(
        --mount "type=bind,src=$cargo_home,dst=$cargo_home"
        --env "CARGO_HOME=$cargo_home"
    )
fi

for var in \
    CARGO_TARGET_DIR CARGO_TERM_COLOR CARGO_INCREMENTAL \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTDOCFLAGS \
    GEOTRACE_C_LIB_DIR \
    RUST_BACKTRACE JUST_COLOR JUST_VERBOSE JUST_TIMESTAMP \
    NEXTEST_PROFILE NEXTEST_NO_TESTS CI GITHUB_ACTIONS; do
    if [[ -v $var ]]; then
        docker_args+=(--env "$var")
    fi
done

exec docker run "${docker_args[@]}" "$CI_IMAGE" bash -c 'exec "$@"' bash "$@"
