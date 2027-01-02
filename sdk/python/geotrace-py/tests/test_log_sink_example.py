from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

EXAMPLE_PATH = Path(__file__).resolve().parents[1] / "examples" / "log_sink.py"


@pytest.mark.parametrize(
    ("encoding", "expected_symbol"),
    [
        ("cp1252", r"\u2248"),
        ("utf-8", "≈"),
    ],
)
def test_log_sink_example_encodes_for_stdout(
    encoding: str, expected_symbol: str
) -> None:
    env = os.environ | {"PYTHONUTF8": "0", "PYTHONIOENCODING": encoding}
    result = subprocess.run(
        [sys.executable, str(EXAMPLE_PATH)],
        capture_output=True,
        env=env,
        check=False,
    )
    assert result.returncode == 0, result.stderr.decode(encoding, errors="replace")
    output = result.stdout.decode(encoding)
    assert "[WARNING] geotrace_sdk.builder:" in output
    assert expected_symbol in output
    assert "[DEBUG] geotrace_sdk.builder:" in output
