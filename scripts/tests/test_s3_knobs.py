"""adr S3's two chart knobs (AO1, AO2, ADR-1651): `numberSeed` and
`projectValidation.orgGrants`. `projectValidation.mode` is removed (yaadgaar
#1170, ADR-1785): the schema closes the block, so a stated `mode` is refused.

Each is required with no default and renders one environment variable the
binary reads with no default. The render check refuses every other value by
name, so a typo fails the render rather than crash-looping the pod.

`numberSeed` is the string `unseeded` or a whole number from 1 to 4294967295.
A values FILE decodes a number as float64, and `quote` alone prints 1614000 as
"1.614e+06", so a number renders `| int64` (yaadgaar 347's lesson): the red case
below is a values file, never `--set`, which yields int64 and cannot see it.
"""

from __future__ import annotations

import shutil
import subprocess
from pathlib import Path

import pytest
import yaml

REPO = Path(__file__).resolve().parents[2]
CHART = REPO / "chart"
CI_VALUES = CHART / "ci" / "values.yaml"


def helm(*arguments: str) -> subprocess.CompletedProcess[str]:
    binary = shutil.which("helm")
    assert binary, "helm is not on PATH; this suite renders the chart (ADR-0650)"
    return subprocess.run([binary, *arguments], capture_output=True, text=True)


def render(tmp_path: Path, overlay: dict | None = None, *extra: str) -> subprocess.CompletedProcess[str]:
    files = ["-f", str(CI_VALUES)]
    if overlay is not None:
        path = tmp_path / "overlay.yaml"
        path.write_text(yaml.safe_dump(overlay))
        files += ["-f", str(path)]
    return helm("template", "x", str(CHART), *files, *extra)


def env(stdout: str) -> dict[str, str]:
    (deployment,) = [d for d in yaml.safe_load_all(stdout) if d and d.get("kind") == "Deployment"]
    container = deployment["spec"]["template"]["spec"]["containers"][0]
    return {e["name"]: e.get("value") for e in container["env"]}


def test_the_ci_values_render_both(tmp_path: Path) -> None:
    result = render(tmp_path)
    assert result.returncode == 0, result.stderr
    rendered = env(result.stdout)
    assert rendered["ADR_NUMBER_SEED"] == "unseeded"
    assert "PROJECT_VALIDATION_MODE" not in rendered
    assert rendered["PROJECT_VALIDATION_ORG_GRANTS"] == "counting"


@pytest.mark.parametrize(
    ("value", "expected"),
    [("unseeded", "unseeded"), (1614, "1614"), (1614000, "1614000"), (4294967295, "4294967295"), ("1614", "1614")],
)
def test_a_usable_seed_renders_as_written_from_a_values_file(tmp_path: Path, value, expected: str) -> None:
    result = render(tmp_path, {"numberSeed": value})
    assert result.returncode == 0, result.stderr
    assert env(result.stdout)["ADR_NUMBER_SEED"] == expected


@pytest.mark.parametrize("value", [None, "", 0, -1, "abc", 1.5, 4294967296, "0123", True, "Unseeded"])
def test_any_other_seed_is_refused_naming_the_key(tmp_path: Path, value) -> None:
    result = render(tmp_path, {"numberSeed": value})
    assert result.returncode != 0, f"{value!r} rendered"
    assert "numberSeed" in result.stderr, result.stderr


@pytest.mark.parametrize("value", ["enforcing", "counting"])
def test_each_validation_value_renders(tmp_path: Path, value: str) -> None:
    result = render(tmp_path, {"projectValidation": {"orgGrants": value}})
    assert result.returncode == 0, result.stderr
    assert env(result.stdout)["PROJECT_VALIDATION_ORG_GRANTS"] == value


@pytest.mark.parametrize("value", [None, "", "open", "Enforcing"])
def test_any_other_validation_value_is_refused_naming_the_key(tmp_path: Path, value) -> None:
    result = render(tmp_path, {"projectValidation": {"orgGrants": value}})
    assert result.returncode != 0, f"orgGrants={value!r} rendered"
    assert "projectValidation.orgGrants" in result.stderr, result.stderr


@pytest.mark.parametrize("value", ["enforcing", "counting"])
def test_a_stated_mode_is_refused_by_the_closed_block(tmp_path: Path, value: str) -> None:
    result = render(tmp_path, {"projectValidation": {"mode": value, "orgGrants": "counting"}})
    assert result.returncode != 0, "projectValidation.mode rendered"
    assert "mode" in result.stderr, result.stderr


def test_the_block_absent_is_refused(tmp_path: Path) -> None:
    result = render(tmp_path, None, "--set", "projectValidation=null")
    assert result.returncode != 0
    assert "projectValidation" in result.stderr, result.stderr
