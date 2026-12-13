#!/usr/bin/env python3
"""Compile TernDock's SVG artwork into the desktop icon sizes with ImageMagick 7."""
from pathlib import Path
import subprocess
from xml.etree import ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
PUBLIC = ROOT / "public"
VARIANTS = PUBLIC / "icons" / "variants"
SOURCE = (PUBLIC / "icon.svg").read_text(encoding="utf-8")

# Tile, scarf, ear cup and beak. The variant IDs are saved in user settings.
COLORS = {
    "bright":        ("#0bb5ff", "#ff6040", "#83e1ff", "#ffd164"),
    "dark":          ("#111827", "#ee6141", "#629cb3", "#eda74f"),
    "colorful":      ("#ff4b68", "#ffb920", "#55e0ce", "#ffd555"),
    "high-contrast": ("#000000", "#ffff37", "#ffffff", "#ffd000"),
    "white-navy":    ("#f5f7fa", "#193a61", "#5884ab", "#b86e16"),
    "white-sky":     ("#f6faff", "#0b6895", "#4fb1d1", "#bd6b14"),
    "white-rose":    ("#fff7f8", "#a71b48", "#e580a2", "#a65c1f"),
    "white-emerald": ("#f5fbf8", "#096750", "#42a994", "#ae6815"),
    "white-amber":   ("#fffbf4", "#9c5615", "#dd9930", "#804113"),
    "white-violet":  ("#faf7ff", "#6342a3", "#a389d5", "#b26c1e"),
    "rainbow":       ("#f8f8fa", "url(#spectrum)", "#166d96", "#cb701d"),
}
SPECTRUM = """<defs><linearGradient id="spectrum" x1="0" y1="0" x2="1" y2="1">
<stop stop-color="#e45655"/><stop offset=".23" stop-color="#e89124"/>
<stop offset=".45" stop-color="#3d9a69"/><stop offset=".66" stop-color="#198fa9"/>
<stop offset=".82" stop-color="#506abe"/><stop offset="1" stop-color="#8e4aa2"/>
</linearGradient></defs>"""


def render(svg: str, target: Path, size: int, inset: int = 0) -> None:
    target.parent.mkdir(parents=True, exist_ok=True)
    artwork = size - inset * 2
    subprocess.run(
        ["magick", "-background", "none", "svg:-", "-filter", "Lanczos",
         "-resize", f"{artwork}x{artwork}!", "-gravity", "center", "-extent",
         f"{size}x{size}", "-depth", "8", "-strip", f"PNG32:{target}"],
        input=svg.encode("utf-8"), check=True,
    )


def main() -> None:
    ET.register_namespace("", "http://www.w3.org/2000/svg")
    for name in ("original", *COLORS):
        svg = SOURCE
        if name in COLORS:
            root = ET.fromstring(SOURCE)
            tile, scarf, earcup, beak = COLORS[name]
            for part, color in (("tile", tile), ("ribbons", scarf), ("scarf", scarf),
                                ("earcup", earcup), ("beak", beak)):
                root.find(f".//*[@id='{part}']").set("fill", color)
            if name == "rainbow":
                root.insert(0, ET.fromstring(SPECTRUM))
            svg = ET.tostring(root, encoding="unicode")
        render(svg, VARIANTS / f"{name}.png", 1024, inset=61)
        render(svg, VARIANTS / "macos" / f"{name}.png", 1024, inset=100)

    render(SOURCE, PUBLIC / "icon-win.png", 1024)
    (PUBLIC / "icon.png").write_bytes((VARIANTS / "original.png").read_bytes())
    render(SOURCE, ROOT / "docs" / "assets" / "brand" / "terndock.png", 512, inset=31)
    for size in (16, 32, 48, 64, 128, 256, 512):
        render(SOURCE, ROOT / "build" / "icons" / f"{size}x{size}.png", size)
    for name, size in (("tray-icon", 16), ("tray-icon@2x", 32)):
        render(SOURCE, PUBLIC / f"{name}.png", size)
    template = (PUBLIC / "tray-iconTemplate.svg").read_text(encoding="utf-8")
    for name, size in (("tray-iconTemplate", 22), ("tray-iconTemplate@2x", 44)):
        render(template, PUBLIC / f"{name}.png", size)
    for target, sizes in [
        (ROOT / "build" / "icon.ico", "256,128,96,64,48,40,32,24,20,16"),
        (PUBLIC / "tray-icon.ico", "64,48,40,32,24,20,16"),
    ]:
        subprocess.run(["magick", str(PUBLIC / "icon-win.png"), "-define",
                        f"icon:auto-resize={sizes}", str(target)], check=True)


if __name__ == "__main__":
    main()
