# TernDock signing policy

Windows installers are built from TernDock's published source by [GitHub Actions](https://github.com/fsyv/TernDock/actions/workflows/release-windows.yml). The [Windows release](https://github.com/fsyv/TernDock/releases) includes the updater signature and SHA-256 checksums. TernDock's updater verifies that the installer and its advertised version match the signature.

The updater signature uses the project's Tauri key. Windows installers currently have no Authenticode publisher certificate. Third-party binaries keep any upstream signatures.

The Windows release workflow receives the signing key only during signing. If the key or release account is compromised, suspend publishing and use the repository's [security reporting channel](.github/SECURITY.md). Key rotation requires a trusted transition because installed clients pin the previous public key.
