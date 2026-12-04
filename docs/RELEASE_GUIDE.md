# SyncForge release guide

SyncForge publishes Windows installers automatically through [the release workflow](../.github/workflows/release.yml). Merging a PR to `main` with a bumped version triggers the build, creates the single `v<version>` tag, generates release notes from GitHub, attaches the Windows installers, and publishes the release.

## 1. Bump the version

You can include the version bump in your final feature PR or on a short release branch from `main`. Run one command to update all four version sources (`package.json`, `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, and `src-tauri/tauri.conf.json`):

```powershell
pnpm run version:bump patch   # or minor, major, or an explicit semver like 0.14.0-beta.1
pnpm run check:version
```

Use `--dry-run` to preview the bump without writing files.

## 2. Merge to `main`

Open the PR, wait for the required CI checks (`Frontend Quality Gate` and `Rust Quality Gate`) to pass, and merge to `main`.

Once merged, [the release workflow](../.github/workflows/release.yml) runs automatically:

1. `detect-release` checks that all four version files match and verifies that `v<version>` does not already exist on `origin` (non-release edits to `package.json` exit cleanly as a no-op).
2. `publish-tauri` runs the Windows cleanup fixture suite, builds the Windows installers with `tauri-apps/tauri-action@v1` (with Rust caching), generates release notes via GitHub's `generate-notes` API, creates the `v<version>` release, and publishes it automatically.
3. Versions containing a hyphen (for example `0.14.0-beta.1`) are marked as prereleases automatically.

No local `pnpm tauri build`, manual `git tag`, or manual draft-publishing step is required for routine releases.

## 3. Manual / draft fallback

If you want to stage a release as a draft or re-run the build for an existing tag, trigger **Release** manually from the GitHub Actions tab (or via `gh workflow run release.yml`) with:

- `draft=true` to leave the GitHub release as a draft for manual note edits before publishing.
- `force=true` to rebuild even if `v<version>` already exists.

## 4. Updater, signing & closeout notes

- Tauri updater artifacts (`latest.json` and `.sig` signatures) are enabled via `bundle.createUpdaterArtifacts: true` in `src-tauri/tauri.conf.json` and signed in CI with `TAURI_SIGNING_PRIVATE_KEY`. Stable builds check `releases/latest/download/latest.json`; opt-in Preview builds also check `app-preview-channel/latest.json`, which is updated automatically when a prerelease is published.
- Windows Authenticode code signing is not yet configured (separate from Tauri updater signature verification).
- If you run local validation (`pnpm run validate:disposable ci:local`) before opening the PR, run `pnpm run clean:preview` at handoff and follow the [closeout checklist](../CONTRIBUTING.md#close-out-the-work) for any task worktrees.
