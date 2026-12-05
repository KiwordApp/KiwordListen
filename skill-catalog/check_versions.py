"""Require a version increase when an existing skill changes in a PR."""
import json
import subprocess
import sys


def git(*args):
    return subprocess.check_output(["git", *args], text=True, encoding="utf-8")


def version(value):
    parts = value.split(".")
    if len(parts) != 3 or any(not p.isdigit() or (len(p) > 1 and p[0] == "0") for p in parts):
        raise ValueError(f"invalid version: {value}")
    return tuple(map(int, parts))


def main(base):
    changed = git("diff", "--name-only", "--no-renames", base + "...HEAD", "--", "skill-catalog/skills/").splitlines()
    ids = {p.split("/")[2] for p in changed if len(p.split("/")) >= 4}
    for identifier in sorted(ids):
        path = f"skill-catalog/skills/{identifier}/metadata.json"
        try:
            old = json.loads(git("show", f"{base}:{path}"))
        except subprocess.CalledProcessError:
            continue  # New skill.
        try:
            new = json.loads(git("show", f"HEAD:{path}"))
        except subprocess.CalledProcessError:
            continue  # Removed skill.
        if version(new["version"]) <= version(old["version"]):
            raise ValueError(f"{identifier}: update the skill version when its files change")


if __name__ == "__main__":
    main(sys.argv[1])
