"""Validate and build the immutable GitHub Release skill catalog."""
import argparse
import hashlib
import json
import re
import zipfile
from pathlib import Path
from urllib.parse import quote

ROOT = Path(__file__).resolve().parent
ID = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
VERSION = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
CATEGORIES = ["meeting", "learning", "interview", "other"]
GROUPS = ["before", "during", "after", "across"]


def build(source: Path, output: Path, repository: str, tag: str) -> None:
    if not re.fullmatch(r"[A-Za-z0-9_-][A-Za-z0-9_.-]*/[A-Za-z0-9_-][A-Za-z0-9_.-]*", repository):
        raise ValueError("invalid repository")
    if not re.fullmatch(r"[A-Za-z0-9_.-]+", tag):
        raise ValueError("invalid tag")
    output.mkdir(parents=True, exist_ok=True)
    catalog = {"schemaVersion": 1, "categories": CATEGORIES, "skills": []}
    directories = sorted(source.iterdir())
    if not directories:
        raise ValueError("catalog has no skills")
    for directory in directories:
        if not directory.is_dir() or directory.is_symlink() or not ID.fullmatch(directory.name):
            raise ValueError(f"invalid skill directory: {directory}")
        metadata = json.loads((directory / "metadata.json").read_text(encoding="utf-8"))
        identifier = metadata.get("id")
        if identifier != directory.name or not VERSION.fullmatch(metadata.get("version", "")):
            raise ValueError(f"invalid id or version: {directory}")
        if any(not isinstance(metadata.get(k), str) or not metadata[k].strip() for k in ("name", "description")):
            raise ValueError(f"missing description or name: {directory}")
        if metadata.get("category") not in CATEGORIES or metadata.get("group") not in GROUPS:
            raise ValueError(f"invalid category or group: {directory}")
        if not isinstance(metadata.get("agents"), list) or not metadata["agents"] or any(a not in ("codex", "claude") for a in metadata["agents"]):
            raise ValueError(f"invalid agents: {directory}")
        if not isinstance(metadata.get("mcp"), list) or any(not isinstance(x, str) or not x for x in metadata["mcp"]):
            raise ValueError(f"invalid mcp list: {directory}")
        skill = (directory / "SKILL.md").read_text(encoding="utf-8")
        if not re.search(rf"\A---\s*\nname:\s*{re.escape(identifier)}\s*\n", skill) or not re.search(r"(?m)^description:\s*\S", skill):
            raise ValueError(f"invalid SKILL.md frontmatter: {directory}")
        archive_name = f"{identifier}-{metadata['version']}.zip"
        archive_path = output / archive_name
        with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            for path in sorted(directory.rglob("*")):
                if path.is_symlink():
                    raise ValueError(f"symlink not allowed: {path}")
                if path.is_file() and path != directory / "metadata.json":
                    archive.write(path, Path(identifier) / path.relative_to(directory))
        digest = hashlib.sha256(archive_path.read_bytes()).hexdigest()
        url = f"https://github.com/{repository}/releases/download/{quote(tag)}/{archive_name}"
        catalog["skills"].append({**metadata, "url": url, "sha256": digest})
    (output / "catalog.json").write_text(json.dumps(catalog, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--repository", required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    build(ROOT / "skills", args.output, args.repository, args.tag)
