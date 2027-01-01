"""Validate plugin manifests and skill files shipped under plugin/skills/."""

from __future__ import annotations

import json
import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parents[2]
SKILLS_DIR = ROOT / "plugin" / "skills"
PLUGIN_README = ROOT / "plugin" / "README.md"
EXPECTED_SKILLS = {
    "impact-analysis",
    "optimize-sql",
    "setup-lineage-meta",
    "sql-audit",
    "transpile-sql",
}
NAME_RE = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")


def _parse_frontmatter(text: str) -> tuple[str, dict[str, str], str]:
    lines = text.splitlines()
    assert lines and lines[0] == "---", "SKILL.md must start with YAML frontmatter delimiter '---'"
    end = lines.index("---", 1)
    raw = "\n".join(lines[1:end])
    fields: dict[str, str] = {}
    for line in lines[1:end]:
        assert ":" in line, f"invalid frontmatter line: {line!r}"
        key, value = line.split(":", 1)
        fields[key.strip()] = value.strip()
    body = "\n".join(lines[end + 1 :]).strip()
    return raw, fields, body


def test_plugin_skills_structure_and_frontmatter() -> None:
    found = {path.name for path in SKILLS_DIR.iterdir() if path.is_dir()}
    assert found == EXPECTED_SKILLS

    readme_text = PLUGIN_README.read_text(encoding="utf-8")
    for skill in sorted(found):
        skill_md = SKILLS_DIR / skill / "SKILL.md"
        assert skill_md.is_file(), f"missing {skill_md}"
        raw, fields, body = _parse_frontmatter(skill_md.read_text(encoding="utf-8"))
        assert len(raw) <= 1024, f"{skill} frontmatter exceeds 1024 characters"
        assert fields.get("name") == skill
        assert NAME_RE.fullmatch(skill), f"invalid skill name: {skill!r}"
        description = fields.get("description", "")
        assert description.startswith("Use when"), f"{skill} description must start with 'Use when'"
        assert len(description) <= 500, f"{skill} description exceeds 500 characters"
        assert body, f"{skill} body must not be empty"
        assert len(body.splitlines()) <= 60, f"{skill} body should stay compact (<= 60 lines)"
        assert f"`{skill}`" in readme_text, f"{skill} missing from plugin/README.md"


def test_plugin_manifests_are_valid_and_consistent() -> None:
    manifest_paths = [
        ROOT / "plugin" / "plugin.json",
        ROOT / ".claude-plugin" / "plugin.json",
        ROOT / ".codex-plugin" / "plugin.json",
    ]
    versions: set[str] = set()
    for path in manifest_paths:
        data = json.loads(path.read_text(encoding="utf-8"))
        assert isinstance(data, dict)
        versions.add(str(data["version"]))
        if path != ROOT / "plugin" / "plugin.json":
            assert data.get("skills") == "./plugin/skills"
    assert len(versions) == 1, f"mismatched plugin versions: {versions}"
