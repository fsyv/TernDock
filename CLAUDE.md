# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commands

```bash
# Install dependencies
npm install

# Prepare assets and launch the Tauri desktop app
npm run dev

# Lint
npm run lint
npm run lint:fix

# Run all tests
npm test

# Run a single test file
node --test --import tsx path/to/file.test.ts

# Build renderer
npm run build

# Package on the target OS
npm run pack:rust:macos
npm run pack:rust:windows
```

## Architecture

TernDock uses Tauri, Rust and a React WebView.

### Desktop host
- `rust/app/src/main.rs` starts the application and registers commands.
- `rust/app/src/bridge.js` exposes the typed `window.netcatty` API to the local renderer.
- `runtime/` contains shared modules and assets used by the Tauri packaging scripts, plugins, AI tools and internal CLI.
- `test-support/` contains reference implementations and test fixtures. Production code must not import it.

### Renderer Process (React + Vite)
Three-layer architecture (see `AGENTS.md` for full detail):

- **`domain/`** — pure TypeScript logic, no side effects. Models (`models.ts`), host helpers, workspace tree operations.
- **`application/state/`** — React hooks that own state and persistence boundaries. Key hooks: `useVaultState` (hosts/keys/snippets), `useSessionState` (terminal sessions/workspace), `useSettingsState` (theme/config).
- **`infrastructure/`** — external edges: `persistence/localStorageAdapter.ts` for storage, `services/` for network calls (Gemini AI, GitHub Gist sync), `config/` for defaults, storage keys, and terminal themes.
- **`components/`** — presentation only. `App.tsx` wires hooks to components; no business logic in components.

### IPC Pattern
UI calls `window.netcatty.*` (via `infrastructure/services/netcattyBridge.ts`) → Tauri IPC → Rust command. Keep native calls behind the typed bridge.

### Key Conventions
- All storage reads/writes go through `localStorageAdapter`; storage keys are in `infrastructure/config/storageKeys.ts`.
- Temporary files must use `tempDirBridge.getTempFilePath(fileName)` — never `os.tmpdir()` directly.
- Aside panels (VaultView subpages) use the shared design system in `components/ui/aside-panel.tsx` — see `AGENTS.md` for usage patterns.
- Renderer code is TypeScript/ESM. Native desktop commands are Rust.
- Path alias `@/` resolves to the repo root (configured in `vite.config.ts` and `tsconfig.json`).

## Reporting Issues & PRs

Issues that skip the format gate are auto-closed. When opening issues (including via `gh` / API):

- Title must start with `[Bug]`, `[Feature]`, or `[Other]` plus a short summary.
- Body must use `.github/ISSUE_TEMPLATE/` (Bug Report or Feature Request) and fill required fields.
- PRs should follow `.github/PULL_REQUEST_TEMPLATE.md`.

See [CONTRIBUTING.md](./CONTRIBUTING.md) and the "Reporting Issues & PRs" section in [AGENTS.md](./AGENTS.md).
