# Release keys

Each release's `SHA256SUMS.txt` is signed with [minisign](https://jedisct1.github.io/minisign/). Facet's updater accepts either public key below. It checks the signature, the version in the signed comment and the installer name, then matches the downloaded file to its SHA256 digest. It verifies them again before starting setup. You can also [verify a download by hand](../../README.md#verify-your-download).

A good signature says that the maintainer's key signed the list, so the file did not change on its way from there to you. It is as trustworthy as the maintainer's keeping of the key, and says nothing about the code itself.

From 0.7.0 on, `facet-update.exe` includes both public keys at build time. It accepts a newer version only when the signed comment is `facet v<version>` and the checksum list names `facet-setup-<version>.exe`.

- `release.pub`: the main key, used for ordinary releases.
- `release-backup.pub`: the backup key, for when the main one is lost.

## How they were made (once)

With minisign 0.12 or later, from the repository root, with the secret keys in a folder outside the repository (to replace a pair, the same way):

```
minisign -G -p packaging/keys/release.pub -s <folder outside the repo>/facet-release.key
minisign -G -p packaging/keys/release-backup.pub -s <folder outside the repo>/facet-release-backup.key
```

minisign asks for a password for each secret key.

- Commit the two `.pub` files. Nothing else from this step goes into the repository.
- The secret keys and their passwords stay with the maintainer. They never go into the repository, onto GitHub or into a workflow. GitHub Actions uses its own identity to attest the installer build.

If the main key is lost or leaks, sign with the backup key ([RELEASING.md](../../RELEASING.md#2-draft-and-sign) says how), say so in the release notes, and make a new backup pair. Copies already installed still trust both keys they shipped with.
