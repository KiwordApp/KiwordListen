# Releasing Kiword Listen

## What reaches users

A release consists of a Git tag and a GitHub release with the installer and
updater assets. The **Release** workflow creates the tag, builds the selected
commit and uploads signed Windows artifacts to a **draft**. Use the workflow
for every release tag. A maintainer tests the draft installer before publishing.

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
2. Dispatch **Release** with `ref` empty (or `main`), `version` empty for a
   patch bump or explicit for the intended version, and `prerelease=false`.
   Keep `bundles=nsis` unless you also need an MSI build.
3. Wait for the signed build to finish. Download the installer from the draft,
   install it and start the application once.
4. Publish the draft from **Releases** and mark it latest for the newest line.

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
   Dispatch **Release** with `ref=release/vX.Y`, `version=X.Y.0` and
   `prerelease=false`. Install and start the final draft installer, then
   publish the stable release as latest.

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
4. Complete the pre-release checks. Dispatch **Release** with
   `ref=release/vX.Y`, an explicit `version=X.Y.Z` (for example, `0.2.2`),
   and `prerelease=false`.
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
- [ ] Before publishing any draft, start a meeting session once with the installed
  build and confirm the application log (`handy.log`) has no `speaker identity
  disabled` line. The unit tests link ONNX Runtime statically, so this is the check
  that the pinned runtime shipped in the installer passes the speaker model self-check.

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
`frontend`, `rust` and `skill-catalog` pass. A required check that never reports
blocks every merge, so add the checks only after they have run, and after the
cold-cache Windows `rust` job has proven that it finishes inside its 60-minute
limit. Then add them to the existing `main` ruleset:

```sh
R=KiwordApp/KiwordListen
ID=$(gh api repos/$R/rulesets --jq '.[] | select(.name=="kiword-main-Require status checks to pass") | .id')
gh api repos/$R/rulesets/$ID --jq '{name,target,enforcement,bypass_actors,conditions,rules} | (.rules[] | select(.type=="required_status_checks") | .parameters.required_status_checks) = [{"context":"frontend"},{"context":"rust"},{"context":"skill-catalog"}]'   | gh api -X PUT repos/$R/rulesets/$ID --input -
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
