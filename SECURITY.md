# Security policy

Rust Partition Manager runs with administrator rights and writes directly to disks, so
security problems matter. Thank you for reporting them responsibly.

## Supported versions

Only the [latest release](https://github.com/Q8Xbox/Rust-Partition-Manager/releases/latest)
receives fixes. The app updates itself from **About → Check for updates**.

## Reporting a vulnerability

**Please do not open a public issue.** Report it privately instead: open the repository's
**Security** tab and choose
[**Report a vulnerability**](https://github.com/Q8Xbox/Rust-Partition-Manager/security/advisories/new).
Only the maintainer can read the report.

Please include:

- the app version and Windows version;
- what an attacker could do, and what they need first (for example a standard user account on the same PC);
- steps or a proof of concept.

You can expect an answer within 7 days. Once a fix is released, the advisory is published, with
credit to you if you'd like it.

## In scope

- Anything that lets a non-administrator change disks, or run code as administrator, through the
  app or its elevated helper (`rpm.exe --apply`).
- The self-update: a way to make the app install a file that is not a signed release.
- Data loss caused by the app writing outside the partition or disk an operation targets.

Bugs that need an administrator who already approved the UAC prompt to act against themselves are
not vulnerabilities, but please report them as ordinary bugs.

## How releases are protected

- Every `rpm.exe` is Authenticode-signed and timestamped (`CN=Rust Partition Manager`, thumbprint
  `6B83F269…457C`).
- The update manifest is signed (RSA-SHA256). The app checks that signature, the file's SHA-256 and
  the exe's own signature before it replaces itself.
- `SHA256SUMS.txt` is attached to every GitHub release.
