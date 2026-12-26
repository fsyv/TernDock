import React, { useState } from 'react';
import { Popover, PopoverClose, PopoverContent, PopoverTrigger } from '../ui/popover';
import { Check, ChevronDown, Columns2, Gauge, LayoutGrid, Monitor, Rows2, Scan, Star, Undo2 } from 'lucide-react';
import { useI18n } from '../../application/i18n/I18nProvider';
import type { VncDisplayControls } from '../../application/state/useVncDisplays';
import { OFFICE_KEYS, type VncQuality, type VncDisplaySelection } from '../../domain/vncDisplays';
import { cn } from '../../lib/utils';
import { tr } from './remoteDesktopHelpers';

function useLabels() {
  const { t } = useI18n();
  return (index: VncDisplaySelection) => {
    if (index === 'all') return tr(t, 'remoteDesktop.vnc.overview', 'Overview');
    return tr(t, 'remoteDesktop.vnc.screen', 'Display {number}', { number: index + 1 });
  };
}

interface VncPanelProps {
  view: VncDisplayControls;
  compact: boolean;
  onCloseAutoFocus?: (event: Event) => void;
}

export function VncScreenSwitcher({ view, compact, onCloseAutoFocus }: VncPanelProps) {
  const { t } = useI18n();
  const label = useLabels();
  if (!view.screens.length) return null;
  const title = tr(t, 'remoteDesktop.display.monitorSwitcher', 'Switch active monitor');
  const options: VncDisplaySelection[] = [...view.screens.map((_, i) => i), 'all'];
  function description(index: VncDisplaySelection) {
    const size = index === 'all' ? view.size : view.screens[index];
    return size ? label(index) + ' · ' + size.width + '×' + size.height : label(index);
  }

  if (view.screens.length !== 2) return (
    <Popover>
      <PopoverTrigger asChild>
        <button type="button" title={title} className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-xs hover:bg-muted">
          <Monitor size={14} />{label(view.selected)}<ChevronDown size={12} />
        </button>
      </PopoverTrigger>
      <PopoverContent onCloseAutoFocus={onCloseAutoFocus} className="w-64 p-2 text-xs">
        <ScreenMap view={view} />
        <div className="mt-2 max-h-56 overflow-auto">
          {options.map(i => <PopoverClose key={i} asChild>
            <button type="button" data-vnc-display={i} aria-pressed={view.selected === i}
              className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left hover:bg-muted aria-pressed:bg-primary/10"
              onClick={() => view.select(i)}>
              {description(i)}{i !== 'all' && view.screens[i].primary && <Star size={12} />}
              {view.selected === i && <Check className="ml-auto" size={12} />}
            </button>
          </PopoverClose>)}
        </div>
      </PopoverContent>
    </Popover>
  );

  return (
    <div role="group" aria-label={title} className="inline-flex h-7 shrink-0 items-center rounded-lg border border-border/60 bg-muted/50 p-0.5">
      {options.map(i => {
        const active = view.selected === i;
        return (
          <button key={i} type="button" data-vnc-display={i} title={description(i)}
            aria-label={label(i)} aria-pressed={active} onClick={() => view.select(i)}
            className={cn('inline-flex h-full min-w-6 items-center justify-center gap-1 rounded-md px-1.5 text-[11px] font-medium transition-colors focus-visible:ring-2 focus-visible:ring-ring',
              active ? 'bg-background text-foreground shadow-sm' : 'text-muted-foreground hover:text-foreground')}>
            {i === 'all' ? <LayoutGrid size={13} /> : (
              <span aria-hidden className={cn('inline-flex h-3 w-4 gap-px', view.arrangement === 'vertical' && 'flex-col')}>
                {view.screens.map((screen, j) => <span key={screen.id} className={cn(
                  'flex-1 rounded-[2px] border border-current',
                  i === j ? active ? 'border-teal-500 bg-teal-500' : 'bg-current' : 'opacity-40',
                )} />)}
              </span>
            )}
            {!compact && label(i)}
          </button>
        );
      })}
    </div>
  );
}

interface QualityProps {
  quality: VncQuality;
  changeQuality: (value: VncQuality) => void;
}

const qualityChoices: readonly VncQuality[] = ['auto', 'high', 'medium', 'low', 'lossless'];

export function VncQualityChoices({ quality, changeQuality, compact }: QualityProps & { compact?: boolean }) {
  const { t } = useI18n();
  return <div className={cn("grid gap-1", compact ? "grid-cols-5" : "grid-cols-1")}>
    {qualityChoices.map(id => {
      const key = `remoteDesktop.quality.${id}`;
      const label = t(key);
      const selected = id === quality;
      return <button key={id} type="button" aria-pressed={selected} aria-label={label}
        title={compact ? label : undefined}
        className={cn('transition-colors', compact
          ? ['rounded border px-1 py-0.5 text-center text-[10px]', selected
            ? 'border-primary/60 bg-primary/15 font-medium text-primary'
            : 'border-border/60 bg-secondary/40 text-muted-foreground hover:bg-accent hover:text-foreground']
          : ['flex items-center gap-1.5 rounded-md px-2 py-1 text-left text-[11px] hover:bg-muted/70',
            selected && 'bg-primary/15 font-medium text-foreground'])}
        onClick={() => changeQuality(id)}>
        {compact ? (id === 'auto' ? label : t(key + '.compact')) : <>
          <Gauge size={11} className="text-muted-foreground" />
          <span className="flex-1">{label}</span>
          {id !== 'medium' && <span className="text-[10px] text-muted-foreground">{t(key + '.badge')}</span>}
          {selected && <Check size={12} className="text-primary" />}
        </>}
      </button>;
    })}
  </div>;
}

export function VncOfficeOptions({ view, quality, changeQuality, compact, onCloseAutoFocus }: VncPanelProps & QualityProps) {
  const { t } = useI18n();
  const presets = [
    ['high', tr(t, 'remoteDesktop.vnc.office', 'Office HD')],
    ['medium', tr(t, 'remoteDesktop.vnc.smooth', 'Smooth')],
    ['low', tr(t, 'remoteDesktop.vnc.economy', 'Data saver')],
  ] as const;
  const title = presets.find(item => item[0] === quality)?.[1] ?? tr(t, 'remoteDesktop.toolbar.quality', 'Quality');
  return <Popover>
    <PopoverTrigger asChild>
      <button type="button" className="flex h-7 shrink-0 items-center gap-1 rounded-md px-1.5 text-xs hover:bg-muted" title={title}>
        <Scan size={14} />{!compact && title}<ChevronDown size={12} />
      </button>
    </PopoverTrigger>
    <PopoverContent onCloseAutoFocus={onCloseAutoFocus} className="w-64 space-y-2 p-3 text-xs">
      {presets.map(([id, name]) => <PopoverClose key={id} asChild>
        <button type="button" aria-pressed={quality === id} className="flex w-full items-center justify-between rounded px-2 py-1 hover:bg-muted aria-pressed:bg-primary/10"
          onClick={() => changeQuality(id)}>{name}{quality === id && <Check size={12} />}</button>
      </PopoverClose>)}
      <div className="flex items-center justify-between border-t pt-2">
        <label className="flex items-center gap-2"><input type="checkbox" checked={!!view.officeKeys}
          onChange={e => view.setOfficeKeys(e.target.checked ? OFFICE_KEYS : '')} />Ctrl → ⌘</label>
        <span className="text-muted-foreground">{tr(t, 'remoteDesktop.vnc.nativeCtrl', 'Right Ctrl stays native')}</span>
      </div>
      {!!view.officeKeys && <div className="flex flex-wrap gap-1">
        {[...OFFICE_KEYS].map(k => <button type="button" key={k} aria-pressed={view.officeKeys.includes(k)}
          className="rounded border px-1.5 py-1 font-mono aria-pressed:border-primary aria-pressed:text-primary"
          onClick={() => view.setOfficeKeys(view.officeKeys.includes(k) ? view.officeKeys.replace(k, '') : view.officeKeys + k)}>{k}</button>)}
      </div>}
    </PopoverContent>
  </Popover>;
}

function ScreenMap({ view, draw = false }: { view: VncDisplayControls; draw?: boolean }) {
  const [box, setBox] = useState<number[] | null>(null);
  const size = view.size;
  if (!size) return null;
  const point = (event: React.PointerEvent<HTMLDivElement>) => {
    const r = event.currentTarget.getBoundingClientRect();
    return [Math.max(0, Math.min(size.width, Math.round((event.clientX - r.left) / r.width * size.width))),
      Math.max(0, Math.min(size.height, Math.round((event.clientY - r.top) / r.height * size.height)))];
  };
  const rect = ([x, y, x2, y2]: number[]) => ({
    x: Math.min(x, x2), y: Math.min(y, y2), width: Math.abs(x - x2), height: Math.abs(y - y2),
  });
  const regions = box ? [...view.screens, { id: -1, ...rect(box) }] : view.screens;
  return <div className={cn('relative mx-auto mt-1 touch-none select-none overflow-hidden rounded bg-muted', draw && 'cursor-crosshair')}
    style={{ aspectRatio: size.width / size.height, width: 'min(100%, ' + (112 * size.width / size.height) + 'px)' }}
    onPointerDown={event => {
      if (!draw || event.button !== 0 || view.screens.length >= 16) return;
      event.currentTarget.setPointerCapture(event.pointerId);
      const start = point(event);
      setBox([...start, ...start]);
    }}
    onPointerMove={event => { if (box) setBox([...box.slice(0, 2), ...point(event)]); }}
    onPointerCancel={() => setBox(null)}
    onPointerUp={event => {
      if (!box) return;
      const next = rect([...box.slice(0, 2), ...point(event)]);
      setBox(null);
      if (next.width >= 32 && next.height >= 32) view.setRegions([...view.screens, { ...next, id: view.screens.length }]);
    }}>
    {regions.map((s, i) => <button type="button" key={s.id} disabled={draw} onClick={() => view.select(i)}
      className={cn('absolute rounded-sm border border-primary/50 text-xs', draw && 'pointer-events-none',
        view.selected === i || s.id === -1 ? 'bg-primary/25' : 'bg-background/50 hover:bg-primary/10')}
      style={{ left: s.x / size.width * 100 + '%', top: s.y / size.height * 100 + '%',
        width: s.width / size.width * 100 + '%', height: s.height / size.height * 100 + '%' }}>{i + 1}</button>)}
  </div>;
}

function Divider({ view }: { view: VncDisplayControls }) {
  const { t } = useI18n();
  const vertical = view.mode === 'vertical';
  const extent = (vertical ? view.size?.height : view.size?.width) ?? 0;
  const position = vertical ? view.screens[1]?.y : view.screens[1]?.x;
  const [draft, setDraft] = useState(String(position));
  if (position == null) return null;
  const valid = Number.isInteger(Number(draft)) && Number(draft) > 0 && Number(draft) < extent;
  return (
    <form className="flex items-center gap-1.5 px-1" onSubmit={event => {
      event.preventDefault();
      if (valid) view.setDivider(Number(draft));
    }}>
      <label className="flex flex-1 items-center justify-between gap-1">
        {vertical ? tr(t, 'remoteDesktop.vnc.height', 'Top height') : tr(t, 'remoteDesktop.vnc.width', 'Left width')}
        <input className="h-7 w-[68px] rounded border bg-background px-1.5 font-mono text-xs" inputMode="numeric"
          value={draft} maxLength={5} onChange={e => setDraft(e.target.value.replace(/\D/g, ''))} />
        <span className="text-muted-foreground">px</span>
      </label>
      <button type="submit" disabled={!valid || Number(draft) === position}
        className="h-7 rounded bg-primary px-2 font-medium text-primary-foreground disabled:opacity-45">
        {tr(t, 'remoteDesktop.display.applyResolution', 'Apply')}
      </button>
    </form>
  );
}

export function VncLayoutOptions({ view }: { view: VncDisplayControls }) {
  const { t } = useI18n();
  const options = [
    ['auto', LayoutGrid, tr(t, 'remoteDesktop.vnc.auto', 'Automatic')],
    ['single', Monitor, tr(t, 'remoteDesktop.display.monitorSingle', 'Single display')],
    ['horizontal', Columns2, tr(t, 'remoteDesktop.vnc.horizontal', 'Side by side')],
    ['vertical', Rows2, tr(t, 'remoteDesktop.vnc.vertical', 'Stacked')],
    ['custom', Scan, tr(t, 'remoteDesktop.vnc.custom', 'Custom regions')],
  ] as const;
  return (
    <section className="mt-2 space-y-2 border-t border-border/60 pt-2">
      <div className="flex items-center justify-between px-1">
        <span className="font-medium">{tr(t, 'remoteDesktop.vnc.layout', 'Screen layout')}</span>
        {view.size && <span className="font-mono text-[10px] text-muted-foreground">{view.size.width}×{view.size.height}</span>}
      </div>
      <div className="grid grid-cols-2 gap-1">
        {options.map(([mode, Icon, name]) => (
          <button key={mode} type="button" data-vnc-layout={mode} aria-pressed={mode === view.mode}
            className={cn('flex items-center gap-1.5 rounded-md px-2 py-1.5 text-left hover:bg-muted',
              mode === view.mode && 'bg-primary/10 font-medium text-primary')} onClick={() => view.changeMode(mode)}>
            <Icon size={13} className="shrink-0" />{name}
          </button>
        ))}
      </div>
      {(view.mode === 'horizontal' || view.mode === 'vertical') && (
        <div className="mt-1 flex items-center justify-between px-1">
          {tr(t, 'remoteDesktop.vnc.count', 'Displays')}
          <div className="flex items-center gap-2">
            <button type="button" className="rounded border px-2 py-1 disabled:opacity-40" disabled={view.count <= 2} onClick={() => view.setCount(view.count - 1)}>−</button>
            {view.count}
            <button type="button" className="rounded border px-2 py-1 disabled:opacity-40" disabled={view.count >= 16} onClick={() => view.setCount(view.count + 1)}>+</button>
          </div>
        </div>
      )}
      {view.source === 'manual' && view.count === 2 && view.mode !== 'custom' &&
        <Divider key={view.mode + ':' + view.screens[1]?.x + ':' + view.screens[1]?.y} view={view} />}
      {view.mode === 'custom' && <div className="mt-2">
        <div className="flex items-center justify-between px-1">
          {tr(t, 'remoteDesktop.vnc.draw', 'Drag to add a region')}
          <button type="button" className="rounded border p-1" disabled={!view.screens.length}
            aria-label={tr(t, 'remoteDesktop.vnc.undo', 'Undo')} onClick={() => view.setRegions(view.screens.slice(0, -1))}><Undo2 size={13} /></button>
        </div>
        <ScreenMap view={view} draw />
      </div>}
      <p className="mt-1 px-1 text-[10px] leading-relaxed text-muted-foreground">
        {tr(t, 'remoteDesktop.vnc.localOnly', 'Saved for this host on this device. Remote display settings are unchanged.')}
      </p>
    </section>
  );
}
