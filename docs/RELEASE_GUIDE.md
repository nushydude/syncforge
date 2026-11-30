# SyncForge release guide

SyncForge publishes Windows installers through [the release workflow](../.github/workflows/release.yml). A `v<version>` source tag starts the build. The workflow attaches installers to a draft GitHub release tagged `app-v<version>`. Confirm authorization before publishing Git refs or the release.

## 1. Establish the release

1. Start from a clean working tree and update local `main`:

   ```powershell
   git status --short
   git switch main
   git pull --ff-only origin main
   ```

2. Choose the next semantic version. Use a patch release for fixes, a minor release for backwards-compatible features, and a major release for breaking changes.
3. Confirm the previous shipped version and its source tag. Inspect the previous two published GitHub release bodies and match their tone and structure. Use the source tag for the commit range.

## 2. Update versions

Create a focused release branch from `main`. Update all four version locations to exactly the same value.

- `package.json`
- `src-tauri/Cargo.toml`
- `src-tauri/Cargo.lock` (the `syncforge` package entry)
- `src-tauri/tauri.conf.json`

Run `pnpm run check:version` to verify alignment.

## 3. Validate

Run the complete local quality gate using an isolated Cargo target.

```powershell
pnpm run validate:disposable ci:local
```

Build the production Tauri bundle on Windows. This runs the frontend production build and produces the native installers.

```powershell
pnpm tauri build
```

Resolve failures before committing the version bump. With the default Cargo target, look under `src-tauri/target/release/bundle/` for the `nsis/` and `msi/` outputs. Keep any installers needed for later evidence outside disposable targets. See [Tauri's Windows installer requirements](https://v2.tauri.app/distribute/windows-installer/#building).

## 4. Merge and identify the release commit

Commit the version change on the release branch, open the authorized PR, and merge after the required checks pass. Update local `main`.

```powershell
git switch main
git pull --ff-only origin main
git status --short --branch
git log -1 --oneline
```

Identify the merged release commit and verify that its tree matches the validated candidate. If the contents differ, rerun the quality gate and production bundle on the release commit before tagging.

## 5. Draft release notes from the source range

Review the commits and diff between the previous source tag and the merged release commit. Replace the placeholders before running these commands.

```powershell
git log --oneline "v<previous-version>..<release-commit>"
git diff --stat "v<previous-version>..<release-commit>"
```

Use this structure when applicable:

```markdown
# SyncForge v<version>

One-sentence summary of the release value.

## Added

### Feature area

- User-visible additions, grouped by area.

## Improved

- Meaningful usability, performance, or reliability improvements.

## Fixed

- Important bug fixes, especially user-visible or data-safety fixes.

## Quality

- Frontend and Rust checks that actually passed.
- Platform-specific validation or known limitations.

## Downloads

- Direct links to the generated installers.
```

Use these rules for the final notes.

- Describe user outcomes, not internal implementation details alone.
- Include only changes supported by the tag range, PR, or verified build output.
- Do not invent test counts, platform support, or signing status.
- Use “Added”, “Improved”, “Fixed”, and “Quality” sections only when they contain real information.
- Mention notable limitations or unsigned artifacts explicitly.
- Link the exact `.exe` and `.msi` assets from the release.
- Preserve the style of the previous releases; do not replace structured notes with a generic placeholder.

## 6. Tag and verify the draft

Create an annotated source tag at the verified commit and push that tag. Replace the placeholders before running the commands.

```powershell
git tag -a "v<version>" "<release-commit>" -m "SyncForge v<version>"
git push origin "v<version>"
```

After the Windows release workflow completes, verify the draft.

1. Confirm the run passed for the expected source tag and commit.
2. Open `app-v<version>` and verify the draft tag, title, and version.
3. Download both Windows installers. Verify the asset names and compare `Get-FileHash -Algorithm SHA256 "<downloaded installer>"` with the published digest when available.
4. Replace the placeholder body with the structured notes. Add direct links to the verified `.exe` and `.msi` assets and review the rendered draft.
5. Publish once these checks pass.

   ```powershell
   gh release edit "app-v<version>" --draft=false
   ```

6. Report the release URL, installer links, workflow result, and any signing limitations.

The workflow passes Tauri updater-signing environment variables through to the build. The current Tauri config does not enable updater artifacts or configure Windows installer code signing. Verify signing claims against the actual assets. See [Tauri updater signing](https://v2.tauri.app/plugin/updater/) and [Windows code signing](https://v2.tauri.app/distribute/sign/windows/).

## 7. Close out local build output

1. Record verified installer names, release URLs and checksum results when digests are available. Keep local installers or supporting evidence needed for verification in a named location outside Cargo targets.
2. Run `pnpm run clean:preview`. The disposable quality gate clears its Cargo output after success. If validation fails or is interrupted, record the exact retained target path printed at launch. Apply manual checkout cleanup only to an authorized absolute path using the [cleanup procedure](../CONTRIBUTING.md#cleaning-generated-files-on-windows).
3. Record what was cleared and where retained evidence lives. Use the [closeout checklist](../CONTRIBUTING.md#close-out-the-work) for any release worktrees.
