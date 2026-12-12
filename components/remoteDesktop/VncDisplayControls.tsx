import React, { useState } from 'react';
import { Columns2, LayoutGrid, Monitor, Rows2 } from 'lucide-react';
import { useI18n } from '../../application/i18n/I18nProvider';
import type { VncDisplayControls } from '../../application/state/useVncDisplays';
import type { VncDisplaySelection } from '../../domain/vncDisplays';
import { cn } from '../../lib/utils';
import { tr } from './remoteDesktopHelpers';

function useLabels(view: VncDisplayControls) {
  const { t } = useI18n();
  return (index: VncDisplaySelection) => {
    if (index === 'all') return tr(t, 'remoteDesktop.vnc.overview', 'Overview');
    if (view.arrangement === 'horizontal') return index === 0
      ? tr(t, 'remoteDesktop.vnc.left', 'Left') : tr(t, 'remoteDesktop.vnc.right', 'Right');
    if (view.arrangement === 'vertical') return index === 0
      ? tr(t, 'remoteDesktop.vnc.top', 'Top') : tr(t, 'remoteDesktop.vnc.bottom', 'Bottom');
    return tr(t, 'remoteDesktop.vnc.screen', 'Display {number}', { number: index + 1 });
  };
}

export function VncScreenSwitcher({ view, compact }: { view: VncDisplayControls; compact: boolean }) {
  const { t } = useI18n();
  const label = useLabels(view);
  if (view.screens.length < 2) return null;
  const title = tr(t, 'remoteDesktop.display.monitorSwitcher', 'Switch active monitor');
  const options: VncDisplaySelection[] = [...view.screens.map((_, i) => i), 'all'];
  function description(index: VncDisplaySelection) {
    const size = index === 'all' ? view.size : view.screens[index];
    return size ? label(index) + ' · ' + size.width + '×' + size.height : label(index);
  }

  if (view.screens.length > 3) return (
    <select aria-label={title} className="h-6 max-w-32 rounded-md border border-border/70 bg-background text-xs"
      value={view.selected} onChange={e => view.select(e.target.value === 'all' ? 'all' : Number(e.target.value))}>
      {options.map(i => <option key={i} value={i}>{description(i)}</option>)}
    </select>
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
      {view.source === 'manual' && <Divider key={view.mode + ':' + view.screens[1]?.x + ':' + view.screens[1]?.y} view={view} />}
      <p className="px-1 text-[11px] leading-relaxed text-muted-foreground">
        {view.source === 'inferred'
          ? tr(t, 'remoteDesktop.vnc.inferred', 'Split evenly based on the desktop size. Choose Single display for an ultrawide screen.')
          : tr(t, 'remoteDesktop.vnc.localOnly', 'Saved for this host on this device. Remote display settings are unchanged.')}
      </p>
    </section>
  );
}
