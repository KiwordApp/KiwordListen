import hashlib
import json
import tempfile
import unittest
import zipfile
from pathlib import Path

from build import ROOT, build


class CatalogTest(unittest.TestCase):
    def test_release_assets_and_checksum(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp)
            build(ROOT / "skills", output, "KiwordApp/KiwordListen", "skills-v1.0.0")
            catalog = json.loads((output / "catalog.json").read_text())
            entry = catalog["skills"][0]
            archive = output / f"{entry['id']}-{entry['version']}.zip"
            self.assertEqual(entry["sha256"], hashlib.sha256(archive.read_bytes()).hexdigest())
            with zipfile.ZipFile(archive) as package:
                self.assertIn(f"{entry['id']}/SKILL.md", package.namelist())
                self.assertNotIn(f"{entry['id']}/metadata.json", package.namelist())

    def test_reject_invalid_repository(self):
        with tempfile.TemporaryDirectory() as temp:
            with self.assertRaises(ValueError):
                build(ROOT / "skills", Path(temp), "../evil", "v1")


if __name__ == "__main__":
    unittest.main()
