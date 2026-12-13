export type VncSize = { width: number; height: number };
export type VncViewport = VncSize & { x: number; y: number };
export type VncScreen = VncViewport & { id: number; primary?: boolean };
export type VncLayoutMode = 'auto' | 'single' | 'horizontal' | 'vertical' | 'custom';
export type VncDisplaySelection = 'all' | number;
export const OFFICE_KEYS = 'ACVXSZFTW';
export type VncQuality = 'auto' | 'high' | 'medium' | 'low' | 'lossless';
export interface VncDisplayPreference {
  officeKeys?: string;
  quality?: VncQuality;
  mode: VncLayoutMode;
  selected?: VncDisplaySelection;
  screenId?: number;
  count?: number;
  extent?: VncSize;
  regions?: VncScreen[];
  // For non-identical screens retain a divider only for the matching extent.
  divider?: { extent: number; position: number };
}

export function vncDisplayPreference(value: unknown): VncDisplayPreference {
  const input = value as Partial<VncDisplayPreference> | null;
  const mode = input?.mode;
  const pref: VncDisplayPreference = {
    mode: mode === 'horizontal' || mode === 'vertical' || mode === 'single' || mode === 'custom' ? mode : 'auto',
  };
  if (input?.count && Number.isInteger(input.count) && input.count >= 2 && input.count <= 16) pref.count = input.count;
  const size = input?.extent;
  if (size && Number.isSafeInteger(size.width) && size.width > 0 && Number.isSafeInteger(size.height) && size.height > 0) {
    pref.extent = size;
    if (validGeometry(input.regions, size)) pref.regions = input.regions;
  }
  if (typeof input?.officeKeys === 'string') pref.officeKeys = [...OFFICE_KEYS].filter(k => input.officeKeys!.includes(k)).join('');
  if (input?.quality && ['auto', 'high', 'medium', 'low', 'lossless'].includes(input.quality)) pref.quality = input.quality;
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
  const count = pref.count ?? 2;
  if (extent < count) return [];
  if (count > 2) return Array.from({ length: count }, (_, id) => {
    const start = Math.floor(id * extent / count);
    const length = Math.floor((id + 1) * extent / count) - start;
    return vertical ? { id, x: 0, y: start, width: size.width, height: length }
      : { id, x: start, y: 0, width: length, height: size.height };
  });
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
  size: VncSize | null, reported: readonly VncScreen[], pref: VncDisplayPreference,
) {
  let screens: VncScreen[] = [];
  let source: 'host' | 'manual' | 'none' = 'none';
  if (size && size.width > 0 && size.height > 0 && pref.mode !== 'single') {
    const matches = !pref.extent || (size.width === pref.extent.width && size.height === pref.extent.height);
    if (pref.mode === 'custom' && matches) {
      screens = validGeometry(pref.regions, size) ? pref.regions : [];
      source = 'manual';
    } else if ((pref.mode === 'vertical' || pref.mode === 'horizontal') && matches) {
      screens = separate(size, pref.mode === 'vertical', pref);
      source = 'manual';
    } else if (reported.length > 1 && validGeometry(reported, size)) {
      // Keep the visual order predictable even when RFB lists the primary first.
      screens = [...reported].sort((a, b) => a.x - b.x || a.y - b.y);
      if (screens.length === 2 && screens[1].y + screens[1].height <= screens[0].y) {
        screens.reverse();
      }
      source = 'host';
    }
  }
  let selected: VncDisplaySelection = 'all';
  if (screens.length && pref.selected !== 'all') {
    const pinned = source === 'host' ? screens.findIndex(s => s.id === pref.screenId) : -1;
    if (pinned >= 0) selected = pinned;
    else if (pref.screenId != null) selected = 'all';
    else if (typeof pref.selected === 'number') selected = screens[pref.selected] ? pref.selected : 'all';
    else selected = Math.max(0, screens.findIndex(s => s.primary));
  }
  return {
    size, source, screens, selected, arrangement: arrangement(screens),
    viewport: selected === 'all' ? null : screens[selected],
    // "Single" is a local display choice, never permission to merge remote monitors.
    disableRemoteResize: screens.length > 0 || reported.length > 1,
  };
}
