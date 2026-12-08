# Contributing to Kiword Listen

## Your first pull request in five steps

1. Fork the repository, or use a branch in the shared repository if you have
   write access. Start from an up-to-date `main`.
2. Create a short-lived branch named `<type>/<slug>`, for example
   `git switch -c fix/audio-endpoint-selection`. Keep the PR to one concern.
3. Give the PR a Conventional Commit title, such as
   `fix(listen): keep the selected audio endpoint after reconnect`. Use the same
   style for commits you want preserved individually.
4. Push the branch and open a PR targeting `main`. Complete the template,
   including why the change is needed, what you tested, and any AI assistance.
   A backport PR targets its release branch.
5. Address review comments and resolve the threads. After the checks pass and
   the latest push has approval, merge and delete the topic branch.

## Branch model

| Branch | When to use it | Where changes go |
| --- | --- | --- |
| `main` | The only long-lived branch and integration line. It must always build and pass the required checks. | All changes arrive by PR. The repository ruleset blocks direct pushes. |
| `<type>/<slug>` | One change based on `main`. | Open a PR to `main` and delete the branch after merge. |
| `release/vX.Y` | Freeze a chosen `main` commit for device testing, or patch a released version from its tag. | Accept fixes through PRs. Retire the branch when its line leaves support. |
| `backport/vX.Y/<slug>` | One cherry-picked fix based on `release/vX.Y`. | Open a PR to that release branch and delete the backport branch after merge. |

The project deliberately has no `develop` branch. Releases are tags. Only the
**Release** workflow creates `vX.Y.Z` (stable) or `vX.Y.Z-rc.N` (candidate).
Retiring a branch preserves its tags and GitHub releases.

## Merging and backporting

Use **Squash and merge** by default and use the PR title as the commit subject.
Choose one of `feat`, `fix`, `docs`, `ci`, `refactor`, `chore`, `perf`, or
`test` for the branch prefix and title type. The title takes the form
`type: description` or `type(scope): description`.

Use **Rebase and merge** only for a multi-commit PR where each commit is
meaningful on its own and has a Conventional Commit subject. Avoid PR merge
commits.

The current `main` ruleset requires one approving review from someone other
than the last pusher and requires all review threads to be resolved. A new push
dismisses stale approvals. Force-pushes and deletion are blocked.

**Revert first** if a merge breaks the build, the tests, or a known device
scenario on `main`. Open a revert PR, then re-land the corrected change by PR.

For a release fix:

1. Merge the fix on `main` and identify the merged commit SHA.
2. If the release branch is missing, create it from the version being patched,
   for example `git switch -c release/v0.2 v0.2.1`, and push the branch.
3. From the current release branch, create `backport/vX.Y/<slug>` and run
   `git cherry-pick -x <sha>`. The `-x` records the source commit.
4. Open a PR targeting `release/vX.Y` and apply the `backport` label.

If divergence prevents a main-first fix, land the fix by PR on the release
branch and immediately open a forward-port PR to `main`. Every fix must exist
on both lines. Before each release cut from a release branch, run
`git cherry -v main release/vX.Y` and account for every `+` line.

## Testing and labels

**PR check** runs on PRs to `main` and `release/**`, and again on every push to `main`. All three jobs must pass:
`frontend` (ESLint and TypeScript), `rust` (Windows library tests), and
`skill-catalog` (catalog tests, version check and dry-run build).

| Label | When to apply it |
| --- | --- |
| `needs-device-test` | The result depends on real hardware, a meeting app, or the in-app updater. Record the scenario, setup and result in the PR. |
| `risk:high` | A regression would have a high impact. Describe the risk in the PR. |
| `backport` | The PR carries a fix to a release line. Link the original fix. |
| `hotfix` | The fix is intended for an urgent patch release. |

Device testing covers audio capture, Bluetooth, Windows audio endpoints, Teams
or Zoom behaviour, and updater changes. Maintainers verify labelled changes on
a pre-release build before cutting the stable release.

Put risky or unfinished features behind a setting that defaults to off or a
non-intrusive mode such as `shadow`. Remove the flag when the feature
graduates. Ship bug fixes without a feature flag.

## AI assistance

AI-assisted contributions are welcome. Disclose the tool, its contribution,
and whether a human reviewed and tested the result in the PR template.
The author remains responsible for understanding and testing the entire change.

## Run the checks locally

**Frontend.** Start at the repository root. The root Bun workspace installs
the dependencies for `handy_core`, which owns the lint script and TypeScript
configuration.

```sh
bun install --frozen-lockfile
cd handy_core
bun run lint
bun run tsc --noEmit
```

**Rust.** Use a Windows x64 development shell with stable Rust and the native
dependencies from the [Windows build workflow](.github/workflows/build.yml).
The [PR workflow](.github/workflows/pr-check.yml) shows the Vulkan SDK,
SPIRV-Headers and VC++ runtime setup, including the DLL search path. It does not
set up ONNX Runtime: without `ORT_PREFER_DYNAMIC_LINK` the `ort` crate links its own
runtime, as in a local build.
After installing workspace dependencies, start at the repository root:

```sh
bun run mcp:sync
cd handy_core
bun run build
cd src-tauri
cargo test --lib
```

The sync command stages the MCP sidecar. The frontend build supplies the
`dist` directory used by Tauri at compile time.

**Skill catalog.** In Bash at the repository root, set `BASE_SHA` to the target
branch's current commit SHA and use Python 3.12. These commands write the
catalog artifacts to a temporary directory.

```bash
python skill-catalog/test_build.py
python skill-catalog/check_versions.py "$BASE_SHA"
python skill-catalog/build.py --repository KiwordApp/KiwordListen --tag "skills-$(git rev-parse HEAD)" --output "$(mktemp -d)"
```

Maintainers can find the freeze, patch, publication and retirement procedures
in [Releasing](RELEASING.md).
