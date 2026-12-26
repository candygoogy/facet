# Releasing Facet

Publish the installer that [CI](.github/workflows/ci.yml) built, installed, tested and removed on `main`. GitHub attests that file. Only the maintainer signs `SHA256SUMS.txt` with [minisign](https://jedisct1.github.io/minisign/). The [release key](packaging/keys/README.md) and its password stay on the maintainer's PC.

Use Git Bash at the repository root, a current [GitHub CLI](https://cli.github.com/) signed in to `candygoogy/facet`, and minisign 0.12 or later. Stop on any error.

## 1. Get the tested installer

Set `version` under `[workspace.package]` in the root `Cargo.toml`, run `cargo build` to update `Cargo.lock`, and commit both after `cargo xtask check` passes. Push `main` and wait for green CI. Stay on that exact commit through signing.

```bash
version=0.6.0
tag=v$version
repo=candygoogy/facet
packaging/sign-release.sh --download "$version"
```

This gets `facet-setup` from successful CI for `HEAD` on `main`. Before saving the installer, `gh attestation verify` checks its bytes, repository, workflow (`ci.yml`), branch and commit. If desktop jobs were skipped or the 14-day artifact expired, run CI manually on `main` at the release commit.

## 2. Draft and sign

Check the version, install the verified file, try Facet and uninstall it. Substitute your notes and key paths below.

```bash
git tag "$tag" HEAD
git push origin "refs/tags/$tag"
gh release create "$tag" "target/ci-release/$tag/facet-setup-$version.exe" \
  --repo "$repo" --draft --verify-tag --title "Facet $version" --notes-file /path/to/notes.md
FACET_SIGN_KEY=/path/to/facet-release.key packaging/sign-release.sh "$version" "target/draft-$tag"
```

The script checks the remote tag against `HEAD`, downloads the draft into a new or empty folder, compares it with the CI download and verifies the draft installer's attestation again. It rejects extra files and mismatched checksums. It signs the list with the trusted comment `facet vX.Y.Z`, verifies it locally and uploads the signature and any missing list. Investigate any mismatch before retrying with a fresh folder.

Set `MINISIGN` for a custom executable or `FACET_BUILT` for a different CI download folder (use that path for the draft too). For the backup key, also set `FACET_RELEASE_KEYS=packaging/keys/release-backup.pub`. `--dry-run` signs files already in the folder after online verification and uploads nothing. Run `packaging/test-sign-release.sh` after script changes.

## 3. Publish

Confirm the draft contains exactly the installer, `SHA256SUMS.txt` and `SHA256SUMS.txt.minisig`.

```bash
gh release edit "$tag" --repo "$repo" --draft=false
```

Check the [Site workflow](https://github.com/candygoogy/facet/actions/workflows/site.yml) on `main` and confirm the [website](https://facet.candygoogy.dev/) links to the new installer. Run Site manually on `main` to retry. Keep the `site-production` environment limited to `main` and its Cloudflare token scoped to the `facet-site` Worker.

If GitHub is down, `.\installer\build.ps1` in PowerShell with Inno Setup 6.7.4 still builds into `target\installer` for local testing. Wait for verified CI before releasing.
