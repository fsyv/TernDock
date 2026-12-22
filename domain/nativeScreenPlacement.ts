import { validScreen, type Screen } from './nativeWorkspace';

export const placementSides = ['left', 'right', 'above', 'below'] as const;
export type PlacementSide = typeof placementSides[number];

/** Attach to a real edge of the outermost screen. A staggered layout need
 * not have any monitor at y=0 along its right edge. Preserve the positions
 * of all other screens, especially those for which access is view-only. */
export function placeOnEdge(screens: readonly Screen[], target: Screen, side: PlacementSide) {
  const rest = screens.filter(screen => screen.id !== target.id);
  if (!rest.length || !target.virtual || target.primary || !rest.every(validScreen)) return;
  const edge = (s: Screen) => side === 'right' ? s.x + s.width : side === 'left' ? -s.x
    : side === 'above' ? -s.y : s.y + s.height;
  const anchor = rest.reduce((a, b) => edge(b) > edge(a) || (edge(b) === edge(a) && b.primary) ? b : a);
  const x = side === 'left' ? anchor.x - target.width : side === 'right' ? anchor.x + anchor.width : anchor.x;
  const y = side === 'above' ? anchor.y - target.height : side === 'below' ? anchor.y + anchor.height : anchor.y;
  if (Number.isInteger(x) && Number.isInteger(y) && x >= -32768 && x <= 32767 && y >= -32768 && y <= 32767) {
    return { x, y };
  }
}

export function nextVirtualDisplay(screens: readonly Screen[]): Screen | undefined {
  let sequence = 1;
  while (screens.some(screen => screen.id === 'new:' + sequence)) sequence++;
  const next: Screen = {
    id: 'new:' + sequence, virtual: true, private: false, primary: !screens.length,
    width: 1920, height: 1080, rotation: 0, x: 0, y: 0, fps: 60, dpi: 100,
  };
  if (!screens.length) return next;
  for (const side of ['right', 'left', 'below', 'above'] as const) {
    const position = placeOnEdge(screens, next, side);
    if (position) return { ...next, ...position };
  }
}
