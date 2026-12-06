# Kiword Skill catalog

Each directory under `skills/` contains `metadata.json`, `SKILL.md`, and any
supporting files. The folder and metadata `id` must match the Skill name in
`SKILL.md`. Change the individual version whenever its contents change.

Run `python skill-catalog/build.py --repository KiwordApp/KiwordListen --tag skills-test --output <directory>` to validate and package the catalog. Every push to `main` that changes the catalog or this workflow is validated and then published as a GitHub Release tagged with the immutable commit SHA. The release is marked as a pre-release so it never becomes the repository's latest release.

The `catalog.json` schema has `schemaVersion`, `categories`, and `skills`.
Each Skill contains its metadata, a release download `url`, and a SHA-256
`sha256` of its ZIP. Consumers must verify the checksum before extraction.
The checksum detects corrupted downloads; it is not an independent signature.
