alias c := check
alias b := build
alias l := clippy
alias t := test
alias r := run
alias cie := ci-essentials
alias cix := ci-extras

import 'container.just'
import 'scripts/container-rust.just'
import 'scripts/fixtures.just'
import 'scripts/reference-assets.just'
import 'scripts/sdk.just'
# Lints the prose of comments, documents and commit messages with vale
mod prose 'scripts/prose.just'
mod qa 'scripts/qa/qa.just'
mod release 'scripts/release.just'

# Arguments that select packages themselves, in place of a recipe's default selection.
SELECTS := '(^|\s)(-p|--package|--workspace)(\s|=|$)'

NIGHTLY := trim(read(justfile_directory() / "scripts/nightly.txt"))

[default]
[private]
default:
    @just --list

# `COMMAND` with `ARGS`, over `DEFAULT` unless `ARGS` select packages.
[private]
_run COMMAND DEFAULT *ARGS:
    {{ COMMAND }} {{ if ARGS =~ SELECTS { "" } else { DEFAULT } }} {{ ARGS }}

[group("native")]
run *ARGS:
    cargo run {{ ARGS }}

# Formats every workspace: `fmt-check-all` is then green whichever one was edited.
[group("native")]
fmt:
    cargo fmt --all
    cargo fmt --manifest-path sdk/python/geotrace-py/Cargo.toml --all
    cargo fmt --manifest-path sdk/rust/geotrace-sdk/fuzz/Cargo.toml --all
    cargo fmt --manifest-path crates/gt-logfile/fuzz/Cargo.toml --all

[group("native")]
fmt-check:
    cargo fmt --all --check

[group("native")]
fmt-check-sdk:
    cargo fmt --manifest-path sdk/python/geotrace-py/Cargo.toml --all --check
    cargo fmt --manifest-path sdk/rust/geotrace-sdk/fuzz/Cargo.toml --all --check
    cargo fmt --manifest-path crates/gt-logfile/fuzz/Cargo.toml --all --check

[group("native")]
fmt-check-all: fmt-check fmt-check-sdk

# Cargo check over the root workspace, or over the packages `ARGS` selects.
[group("native")]
check *ARGS: (_run "cargo check" "--workspace" ARGS)

[group("native")]
check-sdk:
    # geotrace-py declares abi3-py312. PYO3_BUILD_EXTENSION_MODULE=1 builds it as
    # an extension module, which pyo3 configures without an interpreter: the dev
    # image's Python is 3.11.
    PYO3_BUILD_EXTENSION_MODULE=1 cargo check --manifest-path sdk/python/geotrace-py/Cargo.toml
    cargo check --manifest-path sdk/rust/geotrace-sdk/fuzz/Cargo.toml
    cargo check --manifest-path crates/gt-logfile/fuzz/Cargo.toml

[group("native")]
check-all: check check-sdk

[group("native")]
build *ARGS:
    cargo build {{ ARGS }}

# Clippy over the root workspace, or over the packages `ARGS` selects.
# The second pass has the feature `just test` builds with. It changes `reqwest`, so linting the tests without it too would check most crates twice.
[group("native")]
clippy *ARGS: (_clippy-without-self-update ARGS) (_run "cargo clippy --no-deps --all-targets" "--workspace --features geotrace/self-update" ARGS "-- -D warnings")

[private]
_clippy-without-self-update *ARGS:
    {{ if ARGS =~ SELECTS { "" } else { "cargo clippy --workspace --no-deps " + ARGS + " -- -D warnings" } }}

# The workspaces outside the root declare their own lints at `warn` level in
# their manifests: `-D warnings` is where CI turns those into errors.
[group("native")]
clippy-sdk:
    PYO3_BUILD_EXTENSION_MODULE=1 cargo clippy --manifest-path sdk/python/geotrace-py/Cargo.toml --workspace --no-deps --all-targets -- -D warnings
    cargo clippy --manifest-path sdk/rust/geotrace-sdk/fuzz/Cargo.toml --workspace --no-deps --all-targets -- -D warnings
    cargo clippy --manifest-path crates/gt-logfile/fuzz/Cargo.toml --workspace --no-deps --all-targets -- -D warnings

[group("native")]
clippy-all: clippy clippy-sdk

# Every test CI runs. geotrace-py's test binary links libpython, which
# needs an interpreter at its abi3 minimum of 3.12: the dev image has 3.11.
# The fuzz targets set `test = false`.
# `ARGS` that select packages replace the workspace and the feature.
[group("native")]
test *ARGS: (_run "cargo nextest run" "--workspace --features geotrace/self-update" ARGS)

# cargo nextest runs the test targets, so the doctest target needs a run of
# its own. The recipe runs the doc examples of the Rust SDK crates, the two
# whose manifests leave their doctests enabled.
# The crates that set `doctest = false` keep their examples out of the run.
# `ARGS` that select packages replace the two.
[group("native")]
doctest *ARGS: (_run "cargo test --doc" "-p geotrace-sdk -p geotrace-sdk-units" ARGS)

[group("native")]
test-backends:
    @echo "Running tests for pure backend"
    cargo nextest run -p gt-history -p gt-store --test integration --test log_attachments --no-default-features --features backend-pure
    @echo "Running tests for sys backend"
    cargo nextest run -p gt-history -p gt-store --test integration --test log_attachments --no-default-features --features backend-sys

# Match CI's Mesa OpenGL software rasterizer on Linux.
[group("native")]
test-snapshots *ARGS:
    {{ if os() == "linux" { "WGPU_BACKEND=gl LIBGL_ALWAYS_SOFTWARE=1 " } else { "" } }}cargo nextest run --workspace --features geotrace/self-update -E "test(snapshot)" {{ ARGS }}

# Run one Criterion benchmark target, forwarding any trailing Criterion flags.
[group("native")]
bench PACKAGE TARGET *ARGS:
    cargo bench -p {{ PACKAGE }} --bench {{ TARGET }} -- {{ ARGS }}

# Run Criterion benchmark targets once with `--test` to verify their assertions without timing.
[group("native")]
bench-test *ARGS:
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ '{{ ARGS }}' =~ (^|[[:space:]])--bench([[:space:]]|=|$) ]]; then
        cargo bench {{ ARGS }} -- --test
        exit
    fi
    # Enumerate `[[bench]]` targets because Cargo also runs lib unit tests under `--benches`.
    python3 -c '
    import json, subprocess, sys
    args = sys.argv[1:]
    selected = []
    extra = []
    i = 0
    while i < len(args):
        arg = args[i]
        if arg in ("-p", "--package") and i + 1 < len(args):
            selected.append(args[i + 1])
            i += 2
        elif arg.startswith("--package="):
            selected.append(arg.split("=", 1)[1])
            i += 1
        elif arg.startswith("-p="):
            selected.append(arg.split("=", 1)[1])
            i += 1
        else:
            extra.append(arg)
            i += 1
    meta = json.loads(subprocess.check_output(["cargo", "metadata", "--no-deps", "--format-version", "1"]))
    by_pkg = {}
    for pkg in meta["packages"]:
        name = pkg["name"]
        if selected and name not in selected:
            continue
        benches = [t["name"] for t in pkg["targets"] if "bench" in t["kind"]]
        if benches:
            by_pkg[name] = benches
    if not by_pkg:
        sys.exit("error: no [[bench]] targets matched")
    for pkg, benches in sorted(by_pkg.items()):
        cmd = ["cargo", "bench", "-p", pkg]
        for bench in benches:
            cmd += ["--bench", bench]
        cmd += extra + ["--", "--test"]
        subprocess.check_call(cmd)
    ' {{ ARGS }}

[group("native")]
examples:
    #!/usr/bin/env bash
    set -euo pipefail
    # Rewriting the committed fixtures in place would rebuild every crate that embeds them.
    generated=$(mktemp -d)
    trap 'rm -rf -- "$generated"' EXIT
    bash scripts/examples.sh "$generated"
    for fixture in demo_trip/demo_trip gold_dataset/gold gold_dataset/navigation_evidence gold_dataset/host_clock; do
        cmp "tests/fixtures/$fixture.gtd" "$generated/${fixture#*/}.gtd" \
            || { echo "error: $fixture.gtd is out of date, run: cargo run -p geotrace-sdk --example ${fixture%%/*}" >&2; exit 1; }
    done


# Run the gt-snap live-API smoke test against the real Valhalla server
# (network!) - the on-demand drift check for the API boundary.
[group("native")]
snap-live-test:
    cargo nextest run --profile live --run-ignored all -p gt-snap

[group("native")]
sdk-doc:
    RUSTDOCFLAGS="-D warnings" cargo doc -p geotrace-sdk --no-deps

# Build every workspace's docs, or those of the packages `ARGS` selects, failing on broken intra-doc links.
[group("native")]
doc *ARGS:
    #!/usr/bin/env bash
    set -euxo pipefail
    export RUSTDOCFLAGS="-D warnings"
    if {{ if ARGS =~ SELECTS { "true" } else { "false" } }}; then
        cargo doc --no-deps {{ ARGS }}
        exit
    fi
    cargo doc --workspace --no-deps {{ ARGS }}
    PYO3_BUILD_EXTENSION_MODULE=1 cargo doc --manifest-path sdk/python/geotrace-py/Cargo.toml --workspace --no-deps
    cargo doc --manifest-path sdk/rust/geotrace-sdk/fuzz/Cargo.toml --workspace --no-deps
    cargo doc --manifest-path crates/gt-logfile/fuzz/Cargo.toml --workspace --no-deps

# Install the pinned nightly toolchain for fuzzing.
[group("native")]
nightly:
    rustup toolchain install --no-self-update --profile minimal {{ NIGHTLY }}

[group("ci")]
ci: build-images ci-essentials ci-extras ci-sdks

[group("ci")]
ci-essentials BASE="origin/trunk": fmt-check-all clippy-all check-all test doctest examples qa::qa-lint qa::test qa::check-all qa::check-versions qa::check-app doc check-bindings check-c-header sort-check shear typos (prose::added BASE) (qa::check-function-imports-added BASE) (qa::check-inline-modules-added BASE)

[group("ci")]
ci-extras: msrv sdk-msrv sdk-doc osv-scanner lychee

[group("ci")]
ci-sdks: python-sdk build-c fmt-c lint-c test-c fmt-cpp lint-cpp test-cpp qa::generate-gold test-gold-all
