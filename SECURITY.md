# Security

## Report a problem

Please don't open a public issue for a security problem. Report it privately with [GitHub's form](https://github.com/candygoogy/facet/security/advisories/new) (**Report a vulnerability** on the repository's Security tab). Only the maintainer sees the report.

Say which version of Facet and Windows you use, what someone could do with the problem, and the steps that show it. Please leave out screenshots or recordings of private things.

Facet is made by one person in their spare time, so an answer can take a few days.

## Versions that get fixes

Only the [latest release](https://github.com/candygoogy/facet/releases/latest) gets security fixes, as a new release. If you allow Facet to go online, it asks GitHub once a day whether there is a newer version and lets you download and install it when you choose to; otherwise look there from time to time.

## Good to know

- Facet installs for your user only and never needs administrator rights.
- Facet is offline until you allow it, and only `facet-update.exe` can go online, to check GitHub for a new release and download one you choose. Any network connection without your permission, from `facet.exe`, `facet-ui.exe` or `facet-video.exe`, or that sends capture data is a security problem.
- The installer is not code-signed. The README says how to [verify your download](README.md#verify-your-download).
