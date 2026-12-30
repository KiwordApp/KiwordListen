# Releasing Kiword Listen

## What reaches users

A release consists of a Git tag and a GitHub release with the installer and
updater assets. The **Release** workflow creates the tag, builds the selected
commit and uploads signed Windows artifacts to a **draft**. Use the workflow
for every release tag. A maintainer tests the draft installer before publishing.

Every **stable** release also publishes the MCP server to npm and the Official
MCP Registry, and updates the winget package. MCP artifacts share the stable
app release version: the server crate, both npm packages, `server.json`, the
winget manifest, and the release tag all carry the same `X.Y.Z`. Pre-releases
never publish MCP artifacts or bump their versions.

The in-app updater reads
`https://github.com/KiwordApp/KiwordListen/releases/latest/download/latest.json`.
Only the published stable release marked **latest** reaches users through this
URL. Drafts are private to maintainers with access. A published pre-release
is never latest, so testers install its installer by hand.

Use SemVer. The first stable release of a minor line is `X.Y.0`, subsequent
patches use `X.Y.Z`, and candidates use `X.Y.Z-rc.N`. Enter the version
without the leading `v`. The workflow adds it to the tag.

## Release workflow inputs

Open **Actions → Release → Run workflow**. Select `main` for the workflow
definition. Use the separate `ref` input to choose the code to ship.

| Input | Default | What to enter |
| --- | --- | --- |
| `version` | Empty | An unused `X.Y.Z` or `X.Y.Z-rc.N`. A release branch requires an explicit version with the same major and minor. |
| `ref` | Empty (current `main`) | `main`, an existing `release/vX.Y` branch, or an existing `v*` tag. The workflow resolves it once and uses the same commit SHA for the new tag and build. |
| `prerelease` | `false` | Set to `true` for a tester build. Every `-rc.N` version requires `true`. Both settings create a draft. |
| `bundles` | `nsis` | Keep `nsis` for the standard Windows installer and for every `-rc.N` build, because the MSI bundler needs numeric pre-release identifiers. Select `nsis,msi` to build MSI as well for a stable version. |
| `publish` | `false` | Set to `true` to publish the draft automatically once the signed build succeeds (as latest for a stable release, as a pre-release for an RC). Leave `false` to install and start the draft installer before publishing it. |

With an empty version on `main` or a source tag, the workflow increments the
patch of the highest stable version tag in the repository. It skips candidate
tags. If there are no stable tags, it increments the patch of the version in
the selected commit's `handy_core/src-tauri/tauri.conf.json`. An output tag that
already exists is accepted only when it points at the selected commit. That lets you
retry a failed run: set `ref` to that tag and enter its version. Any other existing
tag fails validation. Otherwise a source tag selects code for a **new** version.

## A. Regular release from main

1. Choose this path when `main` is ready to ship without a freeze. Complete the
   applicable checks below, including pre-release device testing for labelled PRs.
2. Bump the MCP server version to the release version in one commit on the code
   being shipped (see [MCP server release](#mcp-server-release-npm--official-mcp-registry)),
   and confirm `npm run mcp:check -- --tag vX.Y.Z` passes for that commit.
3. Dispatch **Release** with `ref` empty (or `main`), `version` empty for a
   patch bump or explicit for the intended version, and `prerelease=false`.
   Keep `bundles=nsis` unless you also need an MSI build.
4. Wait for the signed build to finish. Download the installer from the draft,
   install it and start the application once.
5. Publish the draft from **Releases** and mark it latest for the newest line, or set `publish=true` on the dispatch to publish it automatically after the signed build finishes.
6. Publishing a stable release automatically runs **Publish MCP server**
   (npm + Official MCP Registry). When it finishes, submit the winget update
   with the URL and SHA256 from its run summary (see
   [winget package](#winget-package-kiwordlisten)).

## B. Freeze a release candidate for device testing

1. Select a passing commit on `main`. For a 0.2 freeze, create and push the
   fix-only branch from that commit:

   ```sh
   git switch -c release/v0.2 <main-commit-sha>
   git push -u origin release/v0.2
   ```

2. Check the release branch against `main` as described below. Dispatch
   **Release** with `ref=release/vX.Y`, `version=X.Y.0-rc.1`,
   `prerelease=true`. For the example, enter `release/v0.2` and `0.2.0-rc.1`.
3. Install and start the draft installer. Publish the draft with **Pre-release**
   selected. Have testers install it manually and exercise the labelled device
   scenarios. Record the build, setup and results on the corresponding PRs.
4. Land fixes on `main` first. Cherry-pick each merged fix with `-x` into a
   separate backport PR targeting `release/vX.Y`. For another candidate,
   repeat steps 2 and 3 with the next `rc.N` (for example, `0.2.0-rc.2`).
5. Once the candidate passes, complete the checklist for the final cut.
   Bump the MCP server version to `X.Y.0` on `release/vX.Y` (pre-release
   candidates never bump it). Dispatch **Release** with `ref=release/vX.Y`,
   `version=X.Y.0` and `prerelease=false`. Install and start the final draft
   installer, then publish the stable release as latest. MCP publishing and
   the winget update follow from that stable release.

## C. Patch a released line (hotfix)

1. Confirm the line qualifies under the support policy. Open a fix PR to
   `main` when the affected code still exists there. Apply `hotfix`.
2. Use the existing `release/vX.Y` branch or create it from the tag being
   patched. For example, to patch `v0.2.1`:

   ```sh
   git switch -c release/v0.2 v0.2.1
   git push -u origin release/v0.2
   ```

3. From the release branch, create `backport/vX.Y/<slug>`, run
   `git cherry-pick -x <sha>` with the merged fix SHA, and open a `backport` PR
   to `release/vX.Y`. If divergence requires a release-first fix, immediately
   open a forward-port PR to `main`. Account for the fix on both lines.
4. Complete the pre-release checks. Bump the MCP server version to `X.Y.Z` on
   the release branch and confirm `npm run mcp:check -- --tag vX.Y.Z` passes.
   Dispatch **Release** with `ref=release/vX.Y`, an explicit
   `version=X.Y.Z` (for example, `0.2.2`), and `prerelease=false`.
5. Install and start the draft installer. **For an older minor line, untick
   "Set as the latest release" before publishing.** Otherwise the updater's
   `releases/latest` URL would point to the older line. Publish the draft.

## D. Retire a line

1. After the next minor line ships, allow about two weeks for users to update.
   Confirm the new line is in use and any open backports are accounted for.
2. Delete `release/vX.Y` from the repository. Keep the version tags and GitHub
   releases available. If an exceptional fix qualifies during the remaining
   30-day window, recreate the branch from the affected tag using procedure C.

## Pre-release checklist

- [ ] Before **every cut from a release branch**, update the local branch refs
  and run `git cherry -v main release/vX.Y`. A `+` marks a release patch with
  no equivalent patch on `main`. Trace it to its counterpart or forward-port
  the fix. Document any difference until no `+` line is unexplained.
- [ ] Before the stable cut, review PRs labelled `needs-device-test` merged
  since the previous release and included in this cut. Confirm each scenario
  passed on a pre-release build and the PR records the tested setup.
- [ ] Before publishing any draft, install its actual installer and start the
  application at least once. Check the version and the latest/pre-release
  selection on the draft.
- [ ] Before a stable cut, the MCP server version matches the release version in
  `server/Cargo.toml`, both `packages/*/package.json` files, and `server.json`,
  and `npm run mcp:check -- --tag vX.Y.Z` passes on the tagged commit. Do not
  bump MCP versions for a pre-release candidate.

## Support policy

Only the newest minor line receives normal support. The previous line
qualifies only for security or data-loss fixes and only for 30 days after the
next minor ships. Older lines are retired.

## Maintainer setup (repository admins)

These settings need repository admin rights. The commands assume a POSIX shell
(Git Bash works) and a `gh` login with admin permission on
`KiwordApp/KiwordListen`.

### Required checks

Run the **PR check** workflow first (open a PR or merge to `main`) and wait until
`frontend` and `rust` pass. A required check that never reports
blocks every merge, so add the checks only after they have run, and after the
cold-cache Windows `rust` job has proven that it finishes inside its 60-minute
limit. Then add them to the existing `main` ruleset:

```sh
R=KiwordApp/KiwordListen
ID=$(gh api repos/$R/rulesets --jq '.[] | select(.name=="kiword-main-Require status checks to pass") | .id')
gh api repos/$R/rulesets/$ID --jq '{name,target,enforcement,bypass_actors,conditions,rules} | (.rules[] | select(.type=="required_status_checks") | .parameters.required_status_checks) = [{"context":"frontend"},{"context":"rust"}]'   | gh api -X PUT repos/$R/rulesets/$ID --input -
```

### Release branches

Apply the same rules as `main` to `release/**`: reviewed pull requests, stale
approvals dismissed, threads resolved, approval from someone other than the last
pusher, no force-push and no deletion.

```sh
R=KiwordApp/KiwordListen
for id in $(gh api repos/$R/rulesets --jq '.[] | select(.name | startswith("kiword-main-")) | .id'); do
  gh api repos/$R/rulesets/$id --jq '{name,target,enforcement,bypass_actors,conditions,rules} | .conditions.ref_name.include += ["refs/heads/release/**"]'     | gh api -X PUT repos/$R/rulesets/$id --input -
done
```

### Release tags

Protect `v*` tags from deletion and rewriting. Creation stays open so that the
Release workflow can create them.

```sh
R=KiwordApp/KiwordListen
gh api -X POST repos/$R/rulesets --input - <<'EOF'
{"name":"kiword-tags-protect-releases","target":"tag","enforcement":"active",
 "conditions":{"ref_name":{"include":["refs/tags/v*"],"exclude":[]}},
 "rules":[{"type":"deletion"},{"type":"non_fast_forward"},{"type":"update"}]}
EOF
```

### Branch cleanup

```sh
gh api -X PATCH repos/KiwordApp/KiwordListen -F delete_branch_on_merge=true
```

### Code owners

Decide deliberately whether to add a CODEOWNERS file. The `main` ruleset requires
code-owner review, so adding ownership changes who can approve a pull request.

### Labels

Create the labels `needs-device-test`, `risk:high`, `backport` and `hotfix`
(`gh label create`). Their use is described in [Contributing](CONTRIBUTING.md).

## MCP server release (npm + Official MCP Registry)

The standalone MCP server is published to npm and the Official MCP Registry
whenever a **stable** GitHub release is published. Prereleases are skipped so
the registry entry and npm `latest` always point at the newest stable app.
A release published with `GITHUB_TOKEN` emits no event other workflows can
hear, so the Release workflow dispatches **Publish MCP server** explicitly;
publishing a draft by hand triggers it through `release: published`.

MCP artifacts use the stable app release version; there is no independent MCP
version. **Before tagging a stable release**, set that `X.Y.Z` in
`server/Cargo.toml`, `packages/listen-mcp/package.json` (including its
`optionalDependencies` version), `packages/listen-mcp-win32-x64/package.json`,
and both version fields in `server.json`. Commit the bump so the tagged commit
carries it. The `Publish MCP server` workflow fails fast when they differ;
check locally with:

```sh
npm run mcp:check -- --tag vX.Y.Z
```

One-time repository setup:

- Create the `@kiwordapp` npm organization and add an `NPM_TOKEN` repository
  secret with publish rights (the workflow uses `--provenance`).
- Registry authentication uses GitHub Actions OIDC (`id-token: write`); no
  registry secret is needed.
- To re-run publishing for a stable tag that already exists, open
  **Actions → Publish MCP server → Run workflow** and enter the tag. The run
  checks out that tag, so the tag must contain `server.json`, `packages/` and
  `scripts/check-mcp-release.mjs` (every tag cut after this workflow landed
  does; `v0.1.9` predates them and cannot be replayed). Versions already on
  npm are skipped, so the run is safe to repeat.

On publish, `.github/workflows/publish-mcp.yml`:

1. verifies the release tag, builds `kiword-listen-mcp-server.exe`, and
   publishes `@kiwordapp/listen-mcp-win32-x64` then `@kiwordapp/listen-mcp`
   (the launcher carries `mcpName: io.github.KiwordApp/kiword-listen`);
2. verifies and runs pinned `mcp-publisher` (`v1.8.59`), waits for the npm
   versions, logs in with `login github-oidc`, and runs `publish`;
3. reads the registry back to confirm the new version is listed as latest;
4. writes the winget installer URL and SHA256 into the job summary.

Verify manually after the run:

```sh
curl --get "https://registry.modelcontextprotocol.io/v0.1/servers" \
  --data-urlencode "search=io.github.KiwordApp/kiword-listen" \
  --data-urlencode "version=latest"
```

Clients launch the server with `npx -y @kiwordapp/listen-mcp@latest`, so they
pick up the new version on their next MCP process start without a config change.

## winget package (Kiword.Listen)

The manifest templates live under `packaging/winget/` and target package id
`Kiword.Listen` (product page https://www.kiword.app/listen, source
https://github.com/KiwordApp/KiwordListen). `PackageVersion` is the stable app
release version, the same `X.Y.Z` used by the npm packages and `server.json`.
Submissions go to `microsoft/winget-pkgs` and cover stable releases only; never
submit a release candidate.

For each stable release, take the `InstallerUrl` and `InstallerSha256` from the
`Publish MCP server` run summary and run:

```sh
wingetcreate update Kiword.Listen --version X.Y.Z \
  --urls https://github.com/KiwordApp/KiwordListen/releases/download/vX.Y.Z/Listen_X.Y.Z_x64-setup.exe \
  --submit
```

For the **first** submission, or when `wingetcreate` cannot be used, copy
`packaging/winget/` into a fork of `microsoft/winget-pkgs` at
`manifests/k/Kiword/Listen/<version>/`, fill in the version, `ReleaseDate`,
`InstallerUrl`, and `InstallerSha256`, then open a PR. Validate locally first:

```sh
winget validate --manifest packaging/winget
```

Verify the published package on a clean Windows machine:

```powershell
winget install --id Kiword.Listen -e
```
