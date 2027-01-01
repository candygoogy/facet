# Releasing Facet

Use Git Bash at the repository root, a current [GitHub CLI](https://cli.github.com/) signed in to `candygoogy/facet`, and minisign 0.12 or later. Keep the [release key](packaging/keys/README.md) and its password on the maintainer's PC. Stop on any error.

## 1. Try the CI installer

Set `version` under `[workspace.package]` in the root `Cargo.toml`, run `cargo build` to update `Cargo.lock`, and commit both after `cargo xtask check` passes. Push `main` and wait for green [CI](.github/workflows/ci.yml). Stay on that exact commit through publication.

```bash
version=0.9.1
tag=v$version
folder=target/draft-$tag
packaging/sign-release.sh --download "$version"
```

Install the verified file, try Facet and uninstall it. Check for `facet-update.exe` and [both text recognition files](crates/snip-ocr/models/SOURCE.md) beside `facet.exe`. Check that `THIRD-PARTY.txt` lists the recognition models and the `rten` crates. Try opening a saved picture and reading text with online access off.

Each release script step fetches a fresh copy from successful CI on `main` for `HEAD`, verifies GitHub's attestation and checks that the run attempt stayed green.

## 2. Draft and sign

Substitute your notes and key paths. Use a new or empty signing folder.

```bash
git tag "$tag" HEAD
git push origin "refs/tags/$tag"
gh release create "$tag" "target/ci-release/$tag/facet-setup-$version.exe" \
  --repo candygoogy/facet --draft --verify-tag --title "Facet $version" --notes-file /path/to/notes.md
FACET_SIGN_KEY=/path/to/facet-release.key packaging/sign-release.sh "$version" "$folder"
```

The script compares the draft installer with CI, signs `SHA256SUMS.txt` locally and checks the tag, draft ID and asset digests before each upload. Keep the folder including its hidden `.release` file. Set `MINISIGN` for a custom executable. For the backup key, set `FACET_RELEASE_KEYS=packaging/keys/release-backup.pub` for both signing and publication.

## 3. Publish

Review the draft and notes. This command checks the same run attempt, local signature, tag, draft ID and exactly three remote files with matching SHA-256 digests, then publishes that ID. Avoid concurrent edits. GitHub handles verification and publication as separate requests.

Keep the names `facet-setup-<version>.exe`, `SHA256SUMS.txt` and `SHA256SUMS.txt.minisig`, and the signed comment `facet v<version>`. The updater checks them before it offers the release.

```bash
packaging/sign-release.sh --publish "$version" "$folder"
```

Check the [Site workflow](https://github.com/candygoogy/facet/actions/workflows/site.yml) on `main` and the [website](https://facet.candygoogy.dev/) download link. Run Site manually on `main` to retry. Keep `site-production` limited to `main` and its token scoped to the `facet-site` Worker.

## Recovery

- Investigate mismatches before retrying. The script never overwrites draft assets. For a replacement build, start with a clean draft containing only the newly verified installer and a fresh signing folder. Reuse an existing tag only at the same commit.
- If CI skipped desktop jobs or the artifact expired after 14 days, dispatch CI on `main` only if it still points at the release commit. If it moved, [rerun the entire original CI run within 30 days](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs). A full rerun on `main` runs everything, even for a site-only push. Rerunning only the failed jobs attests nothing if the run had skipped the installer fault tests. Otherwise choose a new reviewed release commit on `main` and a new tag.
- During an outage, `.\installer\build.ps1` in PowerShell with Inno Setup 6.7.4 builds into `target\installer` for local testing. Wait for verified CI to release.
