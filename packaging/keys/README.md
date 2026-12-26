# Release keys

Each release's `SHA256SUMS.txt` is signed with [minisign](https://jedisct1.github.io/minisign/), so anyone can check a download by hand (README, "Verify your download"). Facet itself never checks anything online; these keys are only for people.

A good signature says that the maintainer's key signed the list, so the file did not change on its way from there to you. It is as trustworthy as the maintainer's keeping of the key, and says nothing about the code itself.

This folder holds the public keys:

- `release.pub`: the main key. Every release is signed with it.
- `release-backup.pub`: the backup key, for when the main one is lost.

## How they were made (once)

With minisign 0.12 or later, from the repository root, with the secret keys in a folder outside the repository (to replace a pair, the same way):

```
minisign -G -p packaging/keys/release.pub -s <folder outside the repo>/facet-release.key
minisign -G -p packaging/keys/release-backup.pub -s <folder outside the repo>/facet-release-backup.key
```

minisign asks for a password for each secret key. Then:

- Commit the two `.pub` files. Nothing else from this step goes into the repository.
- The secret keys and their passwords stay with the maintainer. They never go into the repository, onto GitHub or into a workflow. GitHub Actions uses its own identity to attest the installer build.

If the main key is lost or leaks, sign with the backup key (RELEASING.md says how), say so in the release notes, and make a new backup pair.
