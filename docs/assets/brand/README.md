# TernDock artwork

TernDock’s arctic tern wears a blue headset with a terminal prompt and a tangerine scarf. The menu bar uses a single-color silhouette that macOS can tint.

[README logo](terndock.png) · [Vector artwork](../../../public/icon.svg) · [Menu bar mask](../../../public/tray-iconTemplate.svg) · [Windows ICO](../../../build/icon.ico) · [macOS ICNS](../../../build/icon.icns)

## Regenerate icons

From the repository root, run `python scripts/generate-app-icon-variants.py` with ImageMagick 7 and SVG support. It builds the Windows icons, PNG sizes, tray assets, README logo and runtime palettes. The generator uses the SVG IDs `tile`, `ribbons`, `scarf`, `earcup` and `beak`. Keep the palette names stable because the settings store them per user.

For the macOS bundle, run `scripts/generate-mac-icon.sh` on macOS. With the project's Node dependencies installed, the Tauri CLI can also build the ICNS on Windows.

```powershell
node node_modules/@tauri-apps/cli/tauri.js icon public/icon.png -o rust/app/target/tern-icons
Copy-Item -LiteralPath rust/app/target/tern-icons/icon.icns -Destination build/icon.icns
```

Run `node --test scripts/mac-dock-icon.test.cjs electron/bridges/appIconManager.test.cjs` and inspect the 16 px and 32 px icons on light and dark backgrounds.
