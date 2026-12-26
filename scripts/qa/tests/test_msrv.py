"""Tests for scripts/msrv.sh."""

import os
import shlex
import stat
import subprocess
from pathlib import Path

import pytest

from qa._check import repo_root

_SCRIPT = repo_root() / "scripts" / "msrv.sh"


def _run_msrv(
    *args: str, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", str(_SCRIPT), *args],
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )


def _write_executable(path: Path, body: str) -> None:
    path.write_text(body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


def _make_stub_toolchain_env(
    tmp_path: Path, installed: set[str]
) -> tuple[dict[str, str], Path]:
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    log_path = tmp_path / "commands.log"
    quoted_log = shlex.quote(str(log_path))
    installed_list = " ".join(sorted(installed))

    _write_executable(
        bin_dir / "rustup",
        f"""#!/usr/bin/env bash
set -euo pipefail
printf 'rustup %s\\n' "$*" >> {quoted_log}
if [[ "$1" == "run" ]]; then
    for tc in {installed_list}; do
        if [[ "$2" == "$tc" ]]; then
            echo "rustc $tc"
            exit 0
        fi
    done
    exit 1
fi
if [[ "$1" == "toolchain" && "$2" == "install" ]]; then
    echo "installing toolchain"
    exit 0
fi
exit 1
""",
    )
    _write_executable(
        bin_dir / "cargo",
        f"""#!/usr/bin/env bash
set -euo pipefail
printf 'cargo %s\\n' "$*" >> {quoted_log}
""",
    )

    env = os.environ.copy()
    env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
    return env, log_path


@pytest.mark.parametrize(
    ("files", "target", "expected"),
    [
        (
            {"Cargo.toml": '[package]\nname = "demo"\nrust-version = "1.89"\n'},
            "Cargo.toml",
            "1.89",
        ),
        (
            {
                "Cargo.toml": (
                    '[package]\nname = "demo"\nrust-version.workspace = true\n\n'
                    '[workspace.package]\nrust-version = "1.98.1"\n'
                )
            },
            "Cargo.toml",
            "1.98.1",
        ),
        (
            {
                "Cargo.toml": '[workspace]\nmembers = ["crates/sub"]\n\n'
                '[workspace.package]\nrust-version = "1.97.0"\n',
                "crates/sub/Cargo.toml": (
                    '[package]\nname = "sub"\nrust-version.workspace = true\n'
                ),
            },
            "crates/sub/Cargo.toml",
            "1.97.0",
        ),
        (
            {"Cargo.toml": '[workspace.package]\nrust-version = "1.95.0"\n'},
            "Cargo.toml",
            "1.95.0",
        ),
    ],
)
def test_version_reads_declared_rust_version(
    tmp_path: Path, files: dict[str, str], target: str, expected: str
) -> None:
    for rel_path, content in files.items():
        full_path = tmp_path / rel_path
        full_path.parent.mkdir(parents=True, exist_ok=True)
        full_path.write_text(content, encoding="utf-8")

    result = _run_msrv("version", str(tmp_path / target))

    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == expected


@pytest.mark.parametrize(
    ("files", "target"),
    [
        ({"Cargo.toml": '[package]\nname = "demo"\n'}, "Cargo.toml"),
        (
            {"Cargo.toml": '[package]\nname = "demo"\nrust-version = "nightly"\n'},
            "Cargo.toml",
        ),
        (
            {
                "Cargo.toml": '[workspace.package]\nrust-version = "1.99.0"\n',
                "inner/Cargo.toml": '[workspace]\nmembers = ["sub"]\n',
                "inner/sub/Cargo.toml": (
                    '[package]\nname = "sub"\nrust-version.workspace = true\n'
                ),
            },
            "inner/sub/Cargo.toml",
        ),
    ],
)
def test_version_rejects_missing_or_invalid_rust_version(
    tmp_path: Path, files: dict[str, str], target: str
) -> None:
    for rel_path, content in files.items():
        full_path = tmp_path / rel_path
        full_path.parent.mkdir(parents=True, exist_ok=True)
        full_path.write_text(content, encoding="utf-8")

    result = _run_msrv("version", str(tmp_path / target))

    assert result.returncode != 0
    assert "rust-version" in result.stderr


def test_verify_reuses_installed_exact_toolchain(tmp_path: Path) -> None:
    manifest = tmp_path / "Cargo.toml"
    manifest.write_text(
        '[package]\nname = "demo"\nrust-version.workspace = true\n\n'
        '[workspace.package]\nrust-version = "1.98.1"\n',
        encoding="utf-8",
    )
    env, log_path = _make_stub_toolchain_env(tmp_path, installed={"1.98.1"})

    result = _run_msrv("verify", str(manifest), "--workspace", env=env)

    assert result.returncode == 0, result.stderr
    lines = log_path.read_text(encoding="utf-8").splitlines()
    assert lines == [
        "rustup run 1.98.1 rustc --version",
        f"cargo +1.98.1 check --manifest-path {manifest} --workspace",
    ]


def test_verify_reuses_patch_zero_toolchain_for_two_part_msrv(tmp_path: Path) -> None:
    manifest = tmp_path / "Cargo.toml"
    manifest.write_text(
        '[package]\nname = "demo-sdk"\nrust-version = "1.89"\n',
        encoding="utf-8",
    )
    env, log_path = _make_stub_toolchain_env(tmp_path, installed={"1.89.0"})

    result = _run_msrv("verify", str(manifest), env=env)

    assert result.returncode == 0, result.stderr
    lines = log_path.read_text(encoding="utf-8").splitlines()
    assert lines == [
        "rustup run 1.89 rustc --version",
        "rustup run 1.89.0 rustc --version",
        f"cargo +1.89.0 check --manifest-path {manifest}",
    ]


def test_verify_installs_missing_toolchain_and_runs_cargo_check(tmp_path: Path) -> None:
    manifest = tmp_path / "Cargo.toml"
    manifest.write_text(
        '[package]\nname = "demo"\nrust-version = "1.98.1"\n',
        encoding="utf-8",
    )
    env, log_path = _make_stub_toolchain_env(tmp_path, installed=set())

    result = _run_msrv("verify", str(manifest), "--workspace", env=env)

    assert result.returncode == 0, result.stderr
    lines = log_path.read_text(encoding="utf-8").splitlines()
    assert lines == [
        "rustup run 1.98.1 rustc --version",
        "rustup toolchain install --no-self-update --profile minimal 1.98.1",
        f"cargo +1.98.1 check --manifest-path {manifest} --workspace",
    ]
