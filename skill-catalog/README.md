# Kiword Skill catalog

Each directory under `skills/` contains `metadata.json`, `SKILL.md`, and any
supporting files. The folder and metadata `id` must match the Skill name in
`SKILL.md`. Change the individual version whenever its contents change.

Run `python skill-catalog/build.py --repository KiwordApp/KiwordListen --tag skills-v1.0.0 --output <directory>` to validate and package the catalog. Publishing a `skills-v*` tag runs the same build and uploads the catalog and ZIPs to a GitHub Release. Do not reuse tags or overwrite published assets.

The `catalog.json` schema has `schemaVersion`, `categories`, and `skills`.
Each Skill contains its metadata, a release download `url`, and a SHA-256
`sha256` of its ZIP. Consumers must verify the checksum before extraction.
The checksum detects corrupted downloads; it is not an independent signature.
