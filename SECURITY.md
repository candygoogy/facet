# Security

## Report a problem

Please don't open a public issue for a security problem. Report it privately with [GitHub's form](https://github.com/candygoogy/facet/security/advisories/new) (**Report a vulnerability** on the repository's Security tab). Only the maintainer sees the report.

Say which version of Facet and Windows you use, what someone could do with the problem, and the steps that show it. Please leave out screenshots or recordings of private things.

Facet is made by one person in their spare time, so an answer can take a few days.

## Versions that get fixes

Only the [latest release](https://github.com/candygoogy/facet/releases/latest) gets security fixes. Facet starts offline. With your permission it checks GitHub automatically at most once a day, while a Facet window is in front and you're not recording. You choose when to download and install. If you stay offline, check the releases page periodically.

## Good to know

- Facet installs for your user only and never needs administrator rights.
- Facet is offline until you allow it, and only `facet-update.exe` can go online, to check GitHub for a new release and download one you choose. Any network connection without your permission, from `facet.exe`, `facet-ui.exe` or `facet-video.exe`, or that sends capture data is a security problem.
- Before each request and about once a second during downloads, the updater checks for explicit permission in the settings file. Setup can run the updater locally to stop a download or request a safe quit.
- The installer is not code-signed. The updater verifies the signed checksums and the installer's hash again before launching a newer version. You can also [verify a download by hand](README.md#verify-your-download).
