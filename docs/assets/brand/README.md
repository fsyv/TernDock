# TernDock artwork

The fork's desktop mark is an arctic tern flying into a harbor. [ImageGen design](terndock.png) · [Scalable artwork](../../../public/icon.svg) · [Windows application icon](../../../build/icon.ico)

The small window and tray icons use a vector tracing of the bird. Run `python scripts/generate-app-icon-variants.py` with ImageMagick 7 to regenerate the Windows ICOs, runtime palette variants and PNG sizes. The macOS bundle can be regenerated on macOS using `scripts/generate-mac-icon.sh`.

## Original ImageGen brief

> Use case: logo-brand. Create the single master desktop application icon for TernDock, a remote terminal and connection manager. Square canvas. An elegant, unmistakable swift arctic tern sweeping toward the upper right, made from two broad folded-paper planes, a long angular forked tail and one decisive swept-up wing. One small warm saffron beak and a rich turquoise underwing; the primary wing and body are warm ivory. The negative space subtly echoes a terminal chevron. Place the centered bird on a solid midnight petrol rounded-square tile occupying about 92 percent of the canvas. Keep the corners outside the tile genuinely transparent. Deliberately simple flat logo geometry, bold asymmetrical diagonal silhouette, high contrast, no lettering or underscore, no outline, no pattern, no frame, no glow, no mockup, no drop shadow. It should read immediately at 16px on a Windows taskbar. Show only the finished icon, straight on.
