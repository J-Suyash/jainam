# Controlled invoice resources

Copied without modifying the supplied `jainam-sun/invoice-integration` kit.
Fira Sans files retain `fonts/OFL.txt`. The reviewed kit logo has SHA-256
`9f6d794722d58bcc98adb0e8cc1f59b3f749aa8d49d4185fac458bec35bb8504`.

No kit business settings are imported: seller identity, GSTIN and terms must
be entered and explicitly confirmed in the application's versioned settings.
Selecting this logo is explicit; it is not a default or inferred shop identity.

Templates are retained for the forthcoming bounded renderer. Their presence
does not mean a prepared sample archive contains a rendered PDF or is issuable.
No remote packages, template evaluation of captured strings, or extra fonts
are authorized. Any template change requires a new pinned resource version.

## Current platform minimum

The headless invoice file/process backend currently supports Linux/glibc
x86_64/aarch64 only, **glibc 2.28 or newer at application load time**. It imports
`renameat2`; an older glibc may prevent application startup before a runtime
support check can return an error. Deployment packaging must validate this
minimum; older glibc is not claimed safe/compatible. No overwriting rename
fallback is permitted. Windows production remains a target, not current
support: an ACL/reparse-point/no-replace file adapter and bounded Job Object
process backend must be implemented and tested before runtime exposure there.
