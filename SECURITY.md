# Security

## Report a problem

Please don't open a public issue for a security problem. Report it privately with [GitHub's form](https://github.com/candygoogy/facet/security/advisories/new) (**Report a vulnerability** on the repository's Security tab). Only the maintainer sees the report.

Say which version of Facet and Windows you use, what someone could do with the problem, and the steps that show it. Please leave out screenshots or recordings of private things.

Facet is made by one person in their spare time, so an answer can take a few days.

## Versions that get fixes

Only the [latest release](https://github.com/candygoogy/facet/releases/latest) gets security fixes. See [Privacy](README.md#privacy) for how Facet checks for updates and when it needs your permission.

## Good to know

- Facet installs for your user only and never needs administrator rights.
- Facet reads text on your PC. It never sends your captures, files you open or recognised text.
- Only `facet-update.exe` can go online, to check GitHub for a new release and download one you choose. Please report any connection without permission, any connection from `facet.exe`, `facet-ui.exe` or `facet-video.exe`, or any transfer of capture data.
- The installer is not code-signed. The updater verifies the signed checksums and the installer's hash again before launching a newer version. You can also [verify a download by hand](README.md#verify-your-download).
