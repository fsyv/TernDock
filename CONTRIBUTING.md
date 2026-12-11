# Contributing to TernDock

Report bugs through the [TernDock issue templates](https://github.com/fsyv/TernDock/issues/new/choose). Include the release version, the Windows version and steps to reproduce. Use [Discussions](https://github.com/fsyv/TernDock/discussions) for questions, and follow the [security policy](.github/SECURITY.md) for sensitive reports.

## Development

Clone [TernDock](https://github.com/fsyv/TernDock) and install Node.js 22, the Rust MSVC toolchain and the Windows C++ build tools. Run `npm ci --ignore-scripts` to install the renderer dependencies. See the [Windows build and release guide](docs/windows-release.md) for packaging, upstream sync and the release workflow.

Use the [repository conventions](AGENTS.md) to locate the relevant frontend or Rust code. Run the tests for the changed behavior before opening a pull request and fill out the [pull request template](.github/PULL_REQUEST_TEMPLATE.md).

TernDock is distributed under the [GPL-3.0](LICENSE). See [Netcatty](https://github.com/binaricat/Netcatty) for upstream source and contributor credits.
