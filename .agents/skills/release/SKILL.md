---
name: release
description: Prepare, publish, or verify a Ferrune release. Use for version bumps, commit-based release notes, GitHub installers, signed updater manifests, and AUR publication. Preparation alone never authorizes publication.
---

# Release Ferrune

Run from the repository root. Read `AGENTS.md`, the Packaging section of `README.md`, `.github/workflows/release.yml`, and `.github/workflows/aur.yml` first. If the workflows have changed, follow the current files.

## 1. Identify the request

- **Explain or check:** read only. Do not edit, commit, push, tag, or dispatch a workflow.
- **Prepare:** make and test the local version bump. Stop before publishing. Commit locally only if requested.
- **Publish:** require an explicit request to release a particular version or a specified bump such as “next patch”. If the target is ambiguous, ask for it. A request to commit and push fixes is not a release request.

A push to `main` can publish immediately. So can a `v*` tag or a manual `release.yml` run, even with `force=false`. Never use a GitHub dispatch as a dry run. For a non-release push, keep the released version, push only the requested branch, and never send tags. If a bump is pending, keep it off `main` until publication is authorized.

## 2. Check the starting point

Use Bash with `set -euo pipefail`. Keep the same shell for the variables below. Read `[workspace.package].version` in `Cargo.toml` and compare it with `gh release list -R adhi-thirumala/ferrune --limit 10`. Resolve the requested bump once. For example, the next patch after `1.2.3` is `1.2.4`. Set `VERSION` to the approved number without the `v` prefix. Use a stable `X.Y.Z` unless the user requested a prerelease.

```bash
repo=adhi-thirumala/ferrune
tag="v${VERSION:?Set VERSION to the approved release number}"
git remote get-url origin
gh repo view --json nameWithOwner,defaultBranchRef
git fetch --tags origin main
git status --short --branch
git rev-parse HEAD origin/main
git ls-remote --tags origin "refs/tags/$tag" "refs/tags/$tag^{}"
gh run list -R "$repo" --workflow release.yml --limit 5
if gh release view "$tag" -R "$repo" --json url,isDraft,isPrerelease; then
  echo 'Release exists. Verify it in step 5. Do not publish it again.'
fi
```

1. Confirm `origin` and `gh` both point to `adhi-thirumala/ferrune`. Start a new bump on clean `main` at `origin/main`. Stop for unrelated edits, unexpected commits, or another release in progress. Never reset the user's checkout.
2. Continue with a new bump only if the version increases, no tag exists, and GitHub explicitly reports the release was not found. Stop on authorization or network errors. If the tag exists without a release, inspect the matching run before acting. Never move a tag.
3. Inspect `packaging/update/public-keys`. When it lists a key, CI requires a matching `UPDATE_SIGNING_KEY`. Check secret names only with `gh secret list -R "$repo"` if permitted. CI checks the key pair. Never print, replace, or commit a private key. Apple and Windows installer signing are separate from updater signing.
4. For a prerelease, check Arch packaging before pushing. CI marks hyphenated versions as prereleases and skips AUR, but still builds Arch. `makepkg` rejects a hyphen in `pkgver`, and the workflow currently copies `VERSION` directly. Stop if that mapping cannot build the requested version.

## 3. Prepare the version and test it

For a normal release, change only these three files. If resuming an existing bump, check them instead of bumping twice.

1. Set `version` under `[workspace.package]` in `Cargo.toml`. All five crates inherit it. Leave dependency versions and the Rune revision alone.
2. Run `cargo metadata --format-version 1 --offline > /dev/null` to refresh `Cargo.lock`. If the cache lacks a dependency, rerun without `--offline`. Expect only the five workspace package versions to change. Do not run a blanket `cargo update`.
3. Prepend one `<release version="X.Y.Z" date="YYYY-MM-DD"/>` inside `<releases>` in `packaging/linux/im.ferrune.Ferrune.metainfo.xml`. Substitute the actual version and release date from `date -u +%F`. Keep older entries.

Do not bump the three Arch recipes. CI fills in the release versions and checksums. `packaging/arch-git/PKGBUILD` derives its version from Git, and editing it on `main` triggers a separate AUR push.

Run the following in the development environment. Stop on any failure.

```bash
cargo metadata --locked --no-deps --format-version 1 | jq -e --arg v "$VERSION" 'all(.packages[]; .version == $v)'
nix develop --command cargo run --locked -p ferrune-l10n-tool -- check
nix develop --command cargo test --locked --workspace
nix develop --command act --validate -W .github/workflows/release.yml
nix develop --command act -n -W .github/workflows/release.yml \
  -P ubuntu-24.04=catthehacker/ubuntu:act-24.04 -j version workflow_dispatch
git diff --check
git diff -- Cargo.toml Cargo.lock packaging/linux/im.ferrune.Ferrune.metainfo.xml
```

- The `act` dry run needs Docker. It does not test native macOS or Windows builds. Never pass production secrets to `act`.
- If messages changed, run `cargo run -p ferrune-l10n-tool -- update`, translate missing strings, and repeat the checks. Keep unrelated changes out of the bump.
- Workspace tests skip live Matrix tests. For engine changes, use the disposable local homeserver in `README.md` and run `cargo test --locked -p ferrune-core --test live -- --ignored` plus affected test files. For calls, use `--test call` with LiveKit. Inspect `crates/ferrune-core/tests/call-stack/up.sh` first. It removes existing named containers. For UI changes, render the affected scenes using the README's headless commands and inspect the PNGs.

### Preview the release notes

Run `.github/release-notes.sh "$tag" HEAD`. Use a full clone with tags. The script reads published releases from GitHub. It concatenates every commit since the most recently published ancestor, oldest first, including merges and maintenance commits. With no earlier release, it starts at the first commit.

Keep each subject as a Markdown heading and its full body underneath. Do not summarize, filter, or add generated prose. Show the preview to the user. An uncommitted version bump will appear only after you commit it.

**Preparation stops here.** Report the target version, changed files, checks, and blockers. Do not push a prepared bump unless the user authorized publication.

## 4. Publish once

1. Commit only the reviewed bump as `chore(release): bump version to X.Y.Z`, substituting the version. Use the session's selective commit tool. Include the generated `Cargo.lock` changes. Do not include a CI skip directive in a release commit.
2. Confirm the checkout is clean and the release commit is the only commit ahead of `origin/main`. Check the remote again. If it moved, stop and reconcile before publishing.
3. Preview the notes again at the final SHA. Confirm they include the bump commit. Stop if generation fails or the notes are empty. Push the branch once. GitHub Actions runs the same script and publishes its output with `--notes-file`. Do not push a tag, run `gh release create`, or dispatch another build.

```bash
sha=$(git rev-parse HEAD)
test "$(git branch --show-current)" = main
test -z "$(git status --porcelain)"
test "$(git ls-remote origin refs/heads/main | cut -f1)" = "$(git rev-parse HEAD^)"
remote_tag=$(git ls-remote --tags origin "refs/tags/$tag")
test -z "$remote_tag"
notes=$(.github/release-notes.sh "$tag" "$sha")
test -n "$notes"
printf '%s\n' "$notes"
git push --no-follow-tags origin HEAD:refs/heads/main
gh run list -R "$repo" --workflow release.yml --event push --commit "$sha" --json databaseId,headSha,status,url
```

Use the matching `databaseId` as `RUN_ID`. If the run is not visible yet, check the Actions page for that SHA. Do not push again. Run `gh run watch "$RUN_ID" -R "$repo" --exit-status`. Check that **Publish release** ran, not just **Determine version**. A successful run with skipped builds did not publish anything.

## 5. Verify what users receive

```bash
git ls-remote --tags origin "refs/tags/$tag" "refs/tags/$tag^{}"
gh release view "$tag" -R "$repo" --json url,tagName,isDraft,isPrerelease,publishedAt,assets \
  --jq '{url,tagName,isDraft,isPrerelease,publishedAt,files:[.assets[] | {name,size}]}'
gh release download "$tag" -R "$repo" -p latest.json -O - | jq '{app,artifact,channel,sequence,version:.release.version,targets:.release.targets}'
```

- Match the tag's commit to the release run's SHA. For an annotated tag use the peeled `^{}` line. Confirm the release is public and the prerelease flag is correct. For stable releases, check that `gh release view -R "$repo" --json tagName` returns the new tag.
- For a new release, compare `gh release view "$tag" -R "$repo" --json body --jq .body` with the final preview. Ignore only line-ending differences. Report mismatches. Do not overwrite an existing release's notes when rebuilding assets.
- Require nonempty `.deb`, `.rpm`, `.flatpak`, `.pkg.tar.zst`, and `PKGBUILD` assets. Check both `.dmg` and `.app.zip` for each macOS architecture, plus the Windows setup executable and ZIP. The release `PKGBUILD` must name the new version and contain the Arch package's SHA-256.
- With update signing enabled, require `latest.json` for `im.ferrune.Ferrune`, artifact `desktop`, channel `stable`, and the requested version. Check that the sequence increased from the previous release. Match each target's URL, size, and SHA-256 to the asset at this tag, not a `latest` URL. Require signatures. Check that `macos-arm64-dmg` and `darwin-aarch64-dmg` point to `ferrune-macos-aarch64.dmg`. Check that `macos-x64-dmg` and `darwin-x86_64-dmg` point to `ferrune-macos-x86_64.dmg`.
- For stable releases, inspect the AUR job for `ferrune`, `ferrune-bin`, and `ferrune-git`. A missing `AUR_SSH_KEY` produces a successful no-op. Report it as skipped, not published.

## 6. Handle failures without republishing

Use `gh run view "$RUN_ID" -R "$repo" --log-failed`. Check the tag and release again before retrying. If only AUR failed, the GitHub release may already be live. Retry only the failed job after resolving the cause and obtaining authorization. Never delete a release, move a tag, force-push, or use `force=true` to fix a failed check. The workflow's force option overwrites existing assets and requires a separate explicit request.

Report the version, commit SHA, Actions URL, release URL, checks, installer and updater status, AUR result, and any unresolved failure. Distinguish prepared, pushed, and published.
