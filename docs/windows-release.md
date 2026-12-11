# TernDock Windows releases

TernDock publishes Windows x64 from the fork's `main` branch. Each stable version uses the same number as a published Netcatty release. Fork changes land on `main` and ship with the next upstream stable version.

## Sync and validate

Keep the fork as `origin` and add Netcatty as `upstream` with automatic tag fetching disabled.

```sh
git remote add --no-tags upstream https://github.com/binaricat/Netcatty.git
git fetch --no-tags upstream
git merge upstream/main
git push origin main
```

Resolve merge conflicts before publishing. Keep the TernDock release workflow and product links during upstream merges. The workflow requires the upstream release commit to be present in the fork history. Fork tags reference TernDock commits. Fetch specific upstream tags into `FETCH_HEAD` to inspect them in the fork checkout.

Run **TernDock Windows** from GitHub Actions on `main` with the targeted upstream tag to build and check an installer before pushing the release tag. Use the same commit for both runs so the tag can reuse that installer. Download the workflow artifact and run `scripts/check-windows-install.ps1` with its version on a Windows desktop to exercise the WebView2 interface.

## Publish

After checking the installer, tag the accepted `main` commit and push that tag. The command below uses version 1.2.3 as an example.

```sh
git tag -a v1.2.3 <accepted-main-commit> -m "TernDock v1.2.3"
git push origin refs/tags/v1.2.3
```

The tag triggers the Windows release workflow. It validates the upstream tag, installs the resulting NSIS package, tests the installed app and signs the installer for in-app updates. The publishing job uploads the installer, its signature, `latest.json` and SHA-256 checksums before opening the release to users. If uploading failed and the release is still a draft, rerun the workflow on the same tag.

The updater verifies the installer and the version bound to the signature. Keep the public key in `rust/app/tauri.release.windows.json` matched to Actions secrets `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Back up the encrypted private key and its password securely. Existing installations trust the public key they shipped with. [Signing policy](../CODE_SIGNING_POLICY.md)

## Build locally

Install Node.js 22, the Rust MSVC toolchain and the Windows C++ build tools. Run `npm ci --ignore-scripts`, then `npm run pack:rust:windows -- v1.2.3` with the desired stable version. The unsigned installer appears in `release/windows-x64`. Building directly from a stable tagged checkout also works without a version argument.
