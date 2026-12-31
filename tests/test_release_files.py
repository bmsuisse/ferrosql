"""What a release has to carry that no build step checks."""

import json
import pathlib
import re
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parents[1]
WEB = "crates/ferrosql-lineage/web"


def _release_version() -> str:
    match = re.search(r'^version = "(.+)"', (ROOT / "pyproject.toml").read_text(), re.M)
    assert match is not None, "version not found in pyproject.toml"
    return match.group(1)


def test_licence_texts_of_the_embedded_app_ship() -> None:
    pyproject = (ROOT / "pyproject.toml").read_text()
    for name in (f"{WEB}/LICENSE-APACHE-2.0", f"{WEB}/src/THIRD-PARTY.txt"):
        assert f'"{name}"' in pyproject
    notices = (ROOT / WEB / "src/THIRD-PARTY.txt").read_text()
    packages: dict[str, dict[str, Any]] = json.loads((ROOT / WEB / "package-lock.json").read_text())["packages"]
    for path, meta in packages.items():
        name = path.split("node_modules/")[-1]
        # types are not in the bundle
        if path and not meta.get("dev") and not name.startswith("@types/") and name != "csstype":
            assert f"----- {name} {meta['version']} -----" in notices, name


def test_plugin_manifests_match_release_version() -> None:
    version = _release_version()
    for name in ("plugin/plugin.json", ".claude-plugin/plugin.json", ".codex-plugin/plugin.json"):
        data: dict[str, Any] = json.loads((ROOT / name).read_text())
        assert data["version"] == version, name
    assert not (ROOT / "plugin.json").exists(), "root plugin.json should live under plugin/"
    assert not (ROOT / "mcp_config.json").exists(), "root mcp_config.json should live under plugin/"
    agy_manifest: dict[str, Any] = json.loads((ROOT / "plugin/plugin.json").read_text())
    logo = agy_manifest.get("logo")
    assert isinstance(logo, str) and (ROOT / "plugin" / logo).is_file(), logo


def test_plugins_do_not_pin_version_in_uvx() -> None:
    for name in (
        "plugin/mcp_config.json",
        ".claude-plugin/plugin.json",
        ".codex-plugin/mcp.json",
        "README.md",
    ):
        text = (ROOT / name).read_text()
        pins = re.findall(r"ferrosql@(\d[\w.]*|latest)\b", text)
        assert not pins, f"{name} pins unreleased or hardcoded version(s): {pins}"
    for name in ("plugin/mcp_config.json", ".claude-plugin/plugin.json", ".codex-plugin/mcp.json"):
        data: dict[str, Any] = json.loads((ROOT / name).read_text())
        server: dict[str, Any] = data["mcpServers"]["ferrosql"]
        assert server["command"] == "uvx", name
        assert server["args"][:3] == ["ferrosql", "lineage", "mcp"], name
