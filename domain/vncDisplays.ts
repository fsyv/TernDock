export type VncSize = { width: number; height: number };
export type VncViewport = VncSize & { x: number; y: number };
export type VncScreen = VncViewport & { id: number; primary?: boolean };
export type VncLayoutMode = 'auto' | 'single' | 'horizontal' | 'vertical';
export type VncDisplaySelection = 'all' | number;
export interface VncDisplayPreference {
  mode: VncLayoutMode;
  selected?: VncDisplaySelection;
  screenId?: number;
  // For non-identical screens retain a divider only for the matching extent.
  divider?: { extent: number; position: number };
}

export function vncDisplayPreference(value: unknown): VncDisplayPreference {
  const input = value as Partial<VncDisplayPreference> | null;
  const mode = input?.mode;
  const pref: VncDisplayPreference = {
    mode: mode === 'horizontal' || mode === 'vertical' || mode === 'single' ? mode : 'auto',
  };
  const selected = input?.selected;
  if (selected === 'all' || (typeof selected === 'number' && Number.isInteger(selected) && selected >= 0 && selected < 255)) {
    pref.selected = selected;
  }
  if (typeof pref.selected === 'number' && typeof input?.screenId === 'number' && Number.isSafeInteger(input.screenId)) {
    pref.screenId = input.screenId;
  }
  const d = input?.divider;
  if (d && Number.isSafeInteger(d.extent) && Number.isSafeInteger(d.position)
    && d.position > 0 && d.position < d.extent) {
    pref.divider = { extent: d.extent, position: d.position };
  }
  return pref;
}

export function inBounds(rect: VncViewport, width: number, height: number) {
  return [rect.x, rect.y, rect.width, rect.height].every(Number.isSafeInteger)
    && rect.x >= 0 && rect.y >= 0 && rect.width > 0 && rect.height > 0
    && rect.x + rect.width <= width && rect.y + rect.height <= height;
}

export function validGeometry(screens: unknown, size: VncSize): screens is VncScreen[] {
  if (!Array.isArray(screens) || screens.length > 255) return false;
  const ids = new Set<number>();
  for (const screen of screens) {
    if (!screen || !Number.isSafeInteger(screen.id) || screen.id < 0 || screen.id > 0xffffffff
      || ids.has(screen.id) || !inBounds(screen, size.width, size.height)
      || (screen.primary != null && typeof screen.primary !== 'boolean')) return false;
    ids.add(screen.id);
  }
  return true;
}

function separate(size: VncSize, vertical: boolean, pref: VncDisplayPreference): VncScreen[] {
  const extent = vertical ? size.height : size.width;
  if (extent < 2) return [];
  const boundary = pref.divider?.extent === extent ? pref.divider.position : Math.floor(extent / 2);
  return vertical ? [
    { id: 0, x: 0, y: 0, width: size.width, height: boundary },
    { id: 1, x: 0, y: boundary, width: size.width, height: extent - boundary },
  ] : [
    { id: 0, x: 0, y: 0, width: boundary, height: size.height },
    { id: 1, x: boundary, y: 0, width: extent - boundary, height: size.height },
  ];
}

function arrangement(screens: readonly VncScreen[]) {
  if (screens.length === 2) {
    const [a, b] = screens;
    if (a.x + a.width <= b.x) return 'horizontal';
    if (a.y + a.height <= b.y) return 'vertical';
  }
  return 'other';
}

export function resolveVncDisplays(
  size: VncSize | null, reported: readonly VncScreen[], pref: VncDisplayPreference, mac: boolean,
) {
  let screens: VncScreen[] = [];
  let source: 'host' | 'inferred' | 'manual' | 'none' = 'none';
  if (size && size.width > 0 && size.height > 0 && pref.mode !== 'single') {
    if (pref.mode !== 'auto') {
      screens = separate(size, pref.mode === 'vertical', pref);
      source = 'manual';
    } else if (reported.length > 1 && validGeometry(reported, size)) {
      // Keep the visual order predictable even when RFB lists the primary first.
      screens = [...reported].sort((a, b) => a.x - b.x || a.y - b.y);
      if (screens.length === 2 && screens[1].y + screens[1].height <= screens[0].y) {
        screens.reverse();
      }
      source = 'host';
    } else if (reported.length === 0 || mac) {
      // RFB servers can also export one flat image. Only suggest a split for
      // two common landscape aspect ratios; a real ultrawide can keep All.
      const { width, height } = size;
      const horizontal = width >= 2560 && (width * 9 === height * 32 || width * 5 === height * 16);
      const vertical = mac && height >= 1800 && (width * 9 === height * 8 || width * 5 === height * 4);
      if (horizontal || vertical) {
        screens = separate(size, vertical, pref);
        source = 'inferred';
      }
    }
  }
  let selected: VncDisplaySelection = 'all';
  if (screens.length > 1 && pref.selected !== 'all') {
    const pinned = source === 'host' ? screens.findIndex(s => s.id === pref.screenId) : -1;
    if (pinned >= 0) selected = pinned;
    else if (typeof pref.selected === 'number') selected = screens[pref.selected] ? pref.selected : 'all';
    else if (source !== 'inferred' || mac) selected = Math.max(0, screens.findIndex(s => s.primary));
  }
  return {
    size, source, screens, selected, arrangement: arrangement(screens),
    viewport: selected === 'all' ? null : screens[selected],
    // "Single" is a local display choice, never permission to merge remote monitors.
    disableRemoteResize: screens.length > 1 || reported.length > 1,
  };
}
