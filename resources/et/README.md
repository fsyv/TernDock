# Eternal Terminal client

Windows packaging downloads the upstream [Netcatty Eternal Terminal binaries](https://github.com/binaricat/Netcatty-et-bin/releases) with `scripts/fetch-et-binaries.cjs`. The fetcher resolves the release and verifies the asset checksum before installing it under `resources/et/<platform-arch>/`. The Rust NSIS bundle uses `resources/et/win32-x64/et.exe`.

The ET client is built from [EternalTerminal](https://github.com/MisterTea/EternalTerminal). See the upstream release for its source, license and build instructions.
