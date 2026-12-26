#!/usr/bin/env bash
set -euo pipefail

read_msrv() {
    local manifest=$1
    python3 - "$manifest" <<'PY'
import pathlib
import re
import sys
import tomllib

manifest_arg = sys.argv[1]
manifest_path = pathlib.Path(manifest_arg).resolve()
if not manifest_path.is_file():
    sys.exit(f"error: manifest not found: {manifest_arg}")


def load_toml(path: pathlib.Path) -> dict[str, object]:
    with path.open("rb") as fh:
        return tomllib.load(fh)


data = load_toml(manifest_path)
package = data.get("package")
rust_version = package.get("rust-version") if isinstance(package, dict) else None

if isinstance(rust_version, dict) and rust_version.get("workspace") is True:
    rust_version = None
    for directory in (manifest_path.parent, *manifest_path.parent.parents):
        candidate = directory / "Cargo.toml"
        if not candidate.is_file():
            continue
        workspace = load_toml(candidate).get("workspace")
        if isinstance(workspace, dict):
            ws_package = workspace.get("package")
            if isinstance(ws_package, dict) and isinstance(ws_package.get("rust-version"), str):
                rust_version = ws_package["rust-version"]
            break
elif rust_version is None:
    workspace = data.get("workspace")
    if isinstance(workspace, dict):
        ws_package = workspace.get("package")
        if isinstance(ws_package, dict) and isinstance(ws_package.get("rust-version"), str):
            rust_version = ws_package["rust-version"]

if not isinstance(rust_version, str) or not re.fullmatch(r"\d+\.\d+(?:\.\d+)?", rust_version):
    sys.exit(f"error: no valid rust-version declared in {manifest_arg}")

print(rust_version)
PY
}

resolve_toolchain() {
    local msrv=$1
    if rustup run "$msrv" rustc --version >/dev/null 2>&1; then
        printf '%s\n' "$msrv"
        return 0
    fi
    if [[ "$msrv" =~ ^[0-9]+\.[0-9]+$ ]] && rustup run "${msrv}.0" rustc --version >/dev/null 2>&1; then
        printf '%s\n' "${msrv}.0"
        return 0
    fi
    rustup toolchain install --no-self-update --profile minimal "$msrv" >&2
    printf '%s\n' "$msrv"
}

if [[ $# -lt 2 ]]; then
    echo "usage: msrv.sh version|verify MANIFEST [CARGO_CHECK_ARGS...]" >&2
    exit 1
fi

command=$1
manifest=$2
shift 2

case "$command" in
    version)
        if [[ $# -ne 0 ]]; then
            echo "usage: msrv.sh version MANIFEST" >&2
            exit 1
        fi
        read_msrv "$manifest"
        ;;
    verify)
        msrv=$(read_msrv "$manifest")
        toolchain=$(resolve_toolchain "$msrv")
        exec cargo "+$toolchain" check --manifest-path "$manifest" "$@"
        ;;
    *)
        echo "error: unknown subcommand '$command' (expected version or verify)" >&2
        exit 1
        ;;
esac
