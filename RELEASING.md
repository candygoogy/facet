# Releasing Facet

Releases are built on the maintainer's PC and uploaded to a draft GitHub release with the [GitHub CLI](https://cli.github.com) (`gh`). On desktop changes and manual runs, GitHub Actions (`.github/workflows/ci.yml`) runs the desktop checks and builds the two release groups on separate Windows runners. The installer job checks the downloaded executables for test hooks, developer variables and paths of the PC that built them, packages them, and tests installation and removal with Facet running and Windows settings changed. Its installer is kept only for runs on `main`. Website and documentation changes listed in CONTRIBUTING.md skip these jobs. Tests that need a GPU's video engine or real-hardware timing are left out there (`.config/nextest.toml`) and run here. `.github/workflows/advisories.yml` checks the dependencies against the RustSec advisory database weekly and whenever `Cargo.lock` changes. The release itself is built, signed and uploaded here; CI's installer is never published. The one release file is the installer, `facet-setup-X.Y.Z.exe`, next to `SHA256SUMS.txt` and its minisign signature `SHA256SUMS.txt.minisig`.

You need Inno Setup 6, `gh` signed in to the repository, minisign 0.12 or later, Git Bash (for the signing script) and the release key (`packaging/keys/README.md`).

## 1. Build the installer

Set the version in `crates/snip-core/Cargo.toml`; the installer takes it from there. Run `cargo build` once so `Cargo.lock` follows (the installer build uses `--locked`), and commit both. Then, in PowerShell from the repository root:

```
.\installer\build.ps1
```

It runs `cargo xtask check`, builds the three programs in release mode (without the `test-hooks` feature, so no test environment variable is read; `cargo xtask shipped` confirms it, and that no path of this PC is in them), collects the licence texts of every crate they contain into `THIRD-PARTY.txt`, and writes `target\installer\facet-setup-X.Y.Z.exe`. It lists the crates that ship no licence file of their own; they get their licence's standard text. The programs are built in two cargo invocations, `facet-ui.exe` on its own: cargo unifies features across the packages of one invocation, and GPUI's (serde_json's `preserve_order` and others) would otherwise reach `facet.exe` and `facet-video.exe`. `cargo xtask bench`, `smooth` and `e2e` build them the same way (`xtask/src/e2e.rs`, `SHIPPED_INVOCATIONS`). `SNIP_ISCC` (or `-Iscc`) names Inno Setup's `ISCC.exe` if it isn't in the usual place under Program Files (x86).

Install it, try it, and uninstall it before going on.

## 2. Create a draft release

Tag the release commit, push it, and upload the installer to a draft:

```
git tag vX.Y.Z
git push origin main vX.Y.Z
gh release create vX.Y.Z target/installer/facet-setup-X.Y.Z.exe --draft --verify-tag --title "Facet X.Y.Z" --notes-file <notes file>
```

## 3. Sign it

In Git Bash, from the repository root:

```
FACET_SIGN_KEY=<path to facet-release.key> packaging/sign-release.sh X.Y.Z <new empty folder>
```

Only what was built here is signed. In this order, the script:

1. checks that `vX.Y.Z` is still a draft and downloads its files into the folder;
2. compares them with the build in `target\installer`: the draft must hold `facet-setup-X.Y.Z.exe`, byte for byte the one built in step 1, and no other file than `SHA256SUMS.txt` and its signature from an earlier run. A `SHA256SUMS.txt` that is there must list exactly that installer. Otherwise it names each file that differs, signs nothing and uploads nothing;
3. writes `SHA256SUMS.txt` from the installer built here and signs it with the trusted comment `facet vX.Y.Z` (minisign takes the key's password; the script never sees it);
4. verifies the signature with `packaging/keys/release.pub`;
5. uploads `SHA256SUMS.txt.minisig` to the draft, with `SHA256SUMS.txt` when the draft had none.

So keep the build from step 1 until the release is signed. If the script refuses, find out where the other file came from before going on; don't replace the build with the download.


- `MINISIGN` names minisign's exe if it isn't on PATH.
- If the main key is lost, sign with the backup key (`facet-release-backup.key`) and add `FACET_RELEASE_KEYS=packaging/keys/release-backup.pub`.
- `FACET_BUILT` names the folder of the build if it isn't `target/installer` of this checkout.
- `FACET_REPO` names another repository (default `candygoogy/facet`).
- `--dry-run` works on the files already in the folder, without GitHub, and uploads nothing.

If you build again, replace the draft's installer, delete its `SHA256SUMS.txt`, and sign again into a new empty folder.

`packaging/test-sign-release.sh` tests the script with a stand-in for `gh` and a key made for the test; run it after changing the script.

## 4. Publish

Check that the draft holds the installer, `SHA256SUMS.txt` and `SHA256SUMS.txt.minisig`, then:

```
gh release edit vX.Y.Z --draft=false
```

Check the [Site workflow](https://github.com/candygoogy/facet/actions/workflows/site.yml) on `main` and confirm the [website](https://facet.candygoogy.dev/) links to the new installer. Run Site manually on `main` to retry. The charts keep the tested version until the README measurements change.

The `site-production` environment allows only the `main` branch. Its `CLOUDFLARE_ACCOUNT_ID` variable and `CLOUDFLARE_API_TOKEN` secret target the existing `facet-site` Worker. Use Individual Workers Editor for that Worker only.
