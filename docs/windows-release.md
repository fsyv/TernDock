# TernDock desktop releases

TernDock publishes a Windows x64 installer and separate macOS 13+ disk images for Intel and Apple Silicon from the fork's `main` branch. Tags use `vX.Y.Z.R`. The first three numbers identify the published Netcatty release. Start TernDock's revision `R` at 1, increment it for each local release, and reset it to 1 when moving to the next upstream version. For example, `v1.2.3.1` can be followed by `v1.2.3.2` and then `v1.2.4.1`.

## Sync and validate

Keep the fork as `origin`. Add Netcatty once with `git remote add --no-tags upstream https://github.com/binaricat/Netcatty.git`. Fetch each published release into a separate namespace because the fork can have a different commit under the same tag name. The example below targets [Netcatty v1.2.4](https://github.com/binaricat/Netcatty/releases/tag/v1.2.4).

```sh
git fetch --no-tags origin main
git fetch --no-tags upstream refs/tags/v1.2.4:refs/upstream-releases/v1.2.4
git switch -c sync/netcatty-1.2.4 origin/main
git log --oneline --no-merges HEAD..refs/upstream-releases/v1.2.4
git merge --no-ff --no-commit 'refs/upstream-releases/v1.2.4^{commit}'
```

Resolve conflicts and review automatically merged files against the [maintenance checklist](maintenance.md). Preserve the Tauri runtime, native extensions, release workflow and product links. Port relevant Electron behavior to the Tauri implementation. After validation, commit the merge, run `git merge-base --is-ancestor 'refs/upstream-releases/v1.2.4^{commit}' HEAD` and push the sync branch. Open a pull request against the fork's protected `main` branch and wait for both required checks. Merge the pull request with a merge commit. The release workflow requires the upstream release commit in the history of `main`.

Run **TernDock Desktop Release** from GitHub Actions on `main` with the four-part TernDock tag. Leave **Publish** off for a build-only run. The Windows job checks the upstream tag, installs the NSIS package, runs the installed MCP probe, verifies repair and uninstall on a fresh hosted VM, then signs the installer for in-app updates. The Mac jobs build each architecture on its matching runner, mount and validate each DMG, and run the packaged MCP executable. The [macOS development guide](macos-development.md) covers local builds and the separate native WebView test.

## Publish

For a single build and release, dispatch the workflow on `main` with **Publish** enabled. It requires all three installers and successful tests on that commit, checks that `main` has not moved, and creates the tag before publishing. An existing tag must resolve to the same commit.

The workflow also runs automatically when you tag an accepted `main` commit and push that tag.

```sh
git tag -a v1.2.3.1 <accepted-main-commit> -m "TernDock v1.2.3.1"
git push origin refs/tags/v1.2.3.1
```

The publishing job checks all three SHA-256 digests and stages the installers, Windows updater signature, `latest.json` and `SHA256SUMS.txt` in one draft. Once uploaded, the release becomes public. If uploading fails while still in draft, rerun the failed jobs on the same commit. Keep published tags immutable.

The Windows updater reads `latest.json`. On macOS download the matching DMG manually. Mac builds use ad hoc signing and have no Apple notarization.

The updater verifies the installer and the version bound to the signature. Keep the public key in `rust/app/tauri.release.windows.json` matched to Actions secrets `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Back up the encrypted private key and its password securely. Existing installations trust the public key they shipped with. [Signing policy](../CODE_SIGNING_POLICY.md)

## Build locally

The Windows workflows compile a playback-only FFmpeg runtime. To reproduce it on Ubuntu 24.04 or WSL, install `gcc-mingw-w64-x86-64-win32 nasm meson ninja-build pkg-config make curl xz-utils` and run `bash rust/sunshine-player/scripts/build-windows-decoders.sh rust/sunshine-player/target/decoders` from the repository root. In the Windows PowerShell build session, set `$env:TERNDOCK_FFMPEG_RUNTIME = (Resolve-Path rust/sunshine-player/target/decoders).Path` before packaging or running `test-video.ps1`. The SDK still supplies headers, import libraries and the fixture encoder. Without this variable, local builds use the full SDK libraries. A missing file in an explicitly selected runtime fails the build.

Install Node.js 22, the Rust MSVC toolchain and the Windows C++ build tools. Run `npm ci --ignore-scripts`, then `npm run pack:rust:windows -- v1.2.3.1` with the desired stable version. Use the final unsigned installer `release/windows-x64/TernDock_1.2.3.1_x64-setup.exe`. A three-part local build argument defaults to revision 1. Tagged checkouts can omit the argument.

Tauri and the signed `latest.json` version field use `1.2.3+1` internally. Windows metadata, setup names, the registry, the release tag and the app UI all use `1.2.3.1`. The updater compares each number, treating an older three-part installation as revision 0. The packaging script adapts the NSIS files generated by the pinned CLI so both interactive and silent upgrades use numeric comparisons. When updating Tauri, verify the generated templates and NSIS tool path, then run `node --test scripts/windows-release.test.mjs` and check the installed build.


GitHub Copilot CLI is optional. Windows users can install it separately and use the AI settings to detect it again or specify the executable path. Keep the installer free of the CLI and its runtime dependencies.
