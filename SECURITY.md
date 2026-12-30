# Security

## Reporting a problem

Report a vulnerability privately, through GitHub's security advisories for this
repository:

<https://github.com/Developer1010x/open-presser/security/advisories/new>

Do not open a public issue for it. Say which version or commit you used, what
happens, and attach an input that shows it if you can.

## What counts

The decoder reads input from somebody else. These are vulnerabilities:

- any input that makes the library panic, run without end, or take memory
  beyond the `DecodeLimits` given;
- the command line tool changing a file it was not told to write.

The format has no protection against tampering: CRC32 finds accidents only.
An archive changed on purpose that decodes to other bytes is expected. See the
Limitations in the [README](README.md#limitations).

## Supported versions

Fixes are made for the latest release.
