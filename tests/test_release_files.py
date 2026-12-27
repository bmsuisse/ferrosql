"""What a release has to carry that no build step checks."""

import json
import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parents[1]
WEB = "crates/ferrosql-lineage/web"


def test_licence_texts_of_the_embedded_app_ship():
    pyproject = (ROOT / "pyproject.toml").read_text()
    for name in (f"{WEB}/LICENSE-APACHE-2.0", f"{WEB}/src/THIRD-PARTY.txt"):
        assert f'"{name}"' in pyproject
    notices = (ROOT / WEB / "src/THIRD-PARTY.txt").read_text()
    packages = json.loads((ROOT / WEB / "package-lock.json").read_text())["packages"]
    for path, meta in packages.items():
        name = path.split("node_modules/")[-1]
        # types are not in the bundle
        if path and not meta.get("dev") and not name.startswith("@types/") and name != "csstype":
            assert f"----- {name} {meta['version']} -----" in notices, name


def test_plugins_run_the_version_they_were_released_with():
    version = re.search(r'^version = "(.+)"', (ROOT / "pyproject.toml").read_text(), re.M)[1]
    for name in ("mcp_config.json", ".claude-plugin/plugin.json", ".codex-plugin/mcp.json", "README.md"):
        pins = re.findall(r'ferrosql@(\d[\w.]*|latest)\b', (ROOT / name).read_text())
        assert pins and set(pins) == {version}, name
