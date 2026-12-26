import { useCallback, useEffect, useRef, useState, type RefObject } from 'react';
import { windowPlacement, windowResize, type DesktopSurface, type RemoteWindowState } from '../../domain/desktopSurfaces';
import type { DisplayLayout } from '../../domain/nativeWorkspace';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { Switch } from '../ui/switch';
import { SunshineSelect } from './SunshineSelect';
import { useSunshineText } from './useSunshineText';

interface Options {
  sessionId: string;
  state?: RemoteWindowState;
  surfaces?: readonly DesktopSurface[];
  layout?: DisplayLayout;
  enabled: boolean;
  defaultFollow?: boolean;
  detached?: boolean;
  active: boolean;
  surface: RefObject<HTMLElement | null>;
  notify: (message: string) => void;
  afterDismiss: (callback: () => void) => void;
}

function fraction(pos: number, origin: number | undefined, available: number, size: number) {
  if (size >= available) return 0.5;
  if (origin === undefined && (pos < 0 || pos >= available)) return 0.5;
  return (pos - (origin ?? 0)) / (available - size);
}

// Only newly launched resizable windows opt in by default. Geometry changes
// never follow modal popups or a minimized, hidden or unfocused local window.
export function useRemoteWindow({ sessionId, defaultFollow, state, surfaces, layout, enabled, detached,
  active, surface, notify, afterDismiss }: Options) {
  const text = useSunshineText();
  const [choice, setFollow] = useState<boolean>();
  const follow = choice ?? !!defaultFollow;
  const dpi = state?.dpi;
  const displayId = state?.display;
  const current = surfaces?.find(s => s.kind === 'display' && s.id === displayId);
  const movable = enabled && !!state && !state.popup && !state.maximized && !state.minimized;
  const place = useCallback((to: DesktopSurface) => {
    const rect = surface.current?.getBoundingClientRect();
    if (!rect || !dpi || !movable) return;
    const screen = window.screen as Screen & { availLeft?: number; availTop?: number };
    const targetDpi = layout?.screens.find(row => row.id === to.id)?.dpi;
    const scale = to.id === displayId || !targetDpi ? dpi / 96 : targetDpi / 100;
    return windowPlacement(to, scale, {
      width: rect.width, height: rect.height,
      leftRatio: fraction(window.screenX, screen.availLeft, screen.availWidth, window.outerWidth),
      topRatio: fraction(window.screenY, screen.availTop, screen.availHeight, window.outerHeight),
    });
  }, [displayId, dpi, layout, movable, surface]);
  const apply = useCallback((placement: NonNullable<ReturnType<typeof windowPlacement | typeof windowResize>>) => {
    void sunshine.nativeWindow(sessionId, placement).catch(error => {
      setFollow(false);
      notify(String(error));
    });
  }, [sessionId, notify]);

  // A new view can receive its launch default after the first format arrives.
  // Once control has been withdrawn, following requires a new explicit choice.
  const previous = useRef({ sessionId, enabled });
  useEffect(() => {
    if (previous.current.sessionId !== sessionId) setFollow(undefined);
    else if (previous.current.enabled && !enabled) setFollow(false);
    previous.current = { sessionId, enabled };
  }, [enabled, sessionId]);
  const width = current?.width, height = current?.height;
  const lastSize = useRef('');
  useEffect(() => { lastSize.current = ''; }, [sessionId, follow, displayId, dpi]);
  useEffect(() => {
    const el = surface.current;
    if (!el || !follow || !movable || !active || !detached || !width || !height || !displayId || !dpi) return;
    const display = { kind: 'display' as const, id: displayId, title: '', width, height };
    // Settle once after a drag. Opening a menu, receiving a frame or moving
    // the window between monitors must not send another placement request.
    let debounce = 0;
    const resized = () => {
      window.clearTimeout(debounce);
      debounce = window.setTimeout(() => {
        if (!el.isConnected || document.hidden || !document.hasFocus()
          || document.querySelector('[aria-modal="true"],[data-app-lock-overlay]')) return;
        const command = windowResize(display, dpi, el.getBoundingClientRect());
        if (!command) return;
        const key = command.width + 'x' + command.height;
        if (key === lastSize.current) return;
        lastSize.current = key;
        apply(command);
      }, 160);
    };
    const observer = new ResizeObserver(resized);
    observer.observe(el);
    window.addEventListener('focus', resized);
    return () => {
      observer.disconnect();
      window.removeEventListener('focus', resized);
      window.clearTimeout(debounce);
    };
  }, [active, apply, detached, displayId, dpi, follow, height, movable, surface, width]);

  if (!enabled || !state) return null;
  const screens = surfaces?.filter(s => s.kind === 'display' && s.width && s.height) ?? [];
  return <div className="space-y-2 border-b p-2 text-xs">
    <div className="text-muted-foreground">
      {state.minimized ? text('远端已最小化', 'Remote window minimized')
        : state.maximized ? text('远端已最大化', 'Remote window maximized')
        : state.popup ? text('远端正在显示对话框', 'Remote dialog is open')
        : state.foreground ? text('远端前台窗口', 'Active remote window') : text('远端后台窗口', 'Background window')}
      {' · '}{state.width} × {state.height} · {Math.round(state.dpi / 96 * 100)}%
    </div>
    {screens.length > 1 && <div className="flex items-center justify-between gap-2">
      {text('移动到屏幕', 'Move to display')}
      <SunshineSelect label={text('移动远端窗口到屏幕', 'Move remote window to display')}
        value={displayId ?? null} disabled={!movable} className="max-w-[60%]"
        options={screens.map(item => [item.id, item.title] as const)}
        onChange={id => {
          const destination = screens.find(screen => screen.id === id);
          if (destination) afterDismiss(() => {
            const command = place(destination);
            if (command) apply(command);
          });
        }} />
    </div>}
    {detached && current && <label className="flex items-center justify-between gap-2">
      {text('让应用适应窗口大小', 'Resize app to fit window')}
      <Switch checked={follow} disabled={!movable && !follow} onCheckedChange={setFollow} />
    </label>}
  </div>;
}
