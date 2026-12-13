# TernDock signing policy

Windows installers and macOS disk images are built from TernDock's published source by [GitHub Actions](https://github.com/fsyv/TernDock/actions/workflows/release-windows.yml). The [desktop release](https://github.com/fsyv/TernDock/releases) includes the updater signature and SHA-256 checksums. TernDock's updater verifies that the installer and its advertised version match the signature.

The updater signature uses the project's Tauri key. Windows installers currently have no Authenticode publisher certificate. Third-party Windows binaries keep any upstream signatures.

The macOS application and its nested executables use ad hoc signatures. Apple has not notarized the application. Each disk image is mounted and the application signature and architecture are checked before publication. The Tauri updater signature covers the Windows installer only.

The Windows job in the release workflow receives the signing key only during signing. If the key or release account is compromised, suspend publishing and use the repository's [security reporting channel](.github/SECURITY.md). Key rotation requires a trusted transition because installed clients pin the previous public key.
