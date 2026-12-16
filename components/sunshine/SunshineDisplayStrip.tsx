import { ArrowDownLeft, Check, ChevronDown, CornerUpLeft, Monitor, MonitorCog, MonitorUp, Plus } from 'lucide-react';
import type { ReactElement } from 'react';
import { VIRTUAL_SECONDARY_ID, type SunshineConfig } from '../../domain/sunshine';
import { cn } from '../../lib/utils';
import { Button } from '../ui/button';
import {
  ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuLabel,
  ContextMenuSeparator, ContextMenuTrigger,
} from '../ui/context-menu';
import type { SunshineDisplayState } from './useSunshineDisplays';
import { useSunshineText } from './useSunshineText';

interface Props {
  displayState: SunshineDisplayState;
  configure: (patch: SunshineConfig) => void;
  playing: boolean;
  detached: boolean;
  onOpenPanel: () => void;
  onMove: () => void;
  onOpenChange: (open: boolean) => void;
}

export function SunshineDisplayStrip({
  displayState, configure, playing, detached, onOpenPanel, onMove, onOpenChange,
}: Props) {
  const text = useSunshineText();
  const { inventory, output, selectable: active, fixed, liveCapture, busy, returnTarget, canRequestVirtual } = displayState;
  const manage = text('管理屏幕', 'Manage displays');
  const label = (n: number) => text('屏幕 ', 'Screen ') + n;
  const selected = output ? active.indexOf(output) : -1;
  // When the host list lags behind capture, only expose details and scaling.
  // Do not infer a display ID, number or permission to create another VDD.
  const current = selected >= 0 ? label(output?.number ?? selected + 1)
    : liveCapture && inventory?.currentVirtual ? text('虚拟屏', 'Virtual') : text('屏幕', 'Displays');
  const newDisplay = text('添加虚拟副屏', 'Add virtual display');
  const back = text('切回主屏，虚拟屏由 Sunshine 管理', 'Return to primary. Sunshine manages the virtual display.');
  const iconButton = 'size-7 text-xs focus-visible:ring-2 focus-visible:ring-ring';

  function withMenu(button: ReactElement, detail: string, target?: { id: string; name: string }) {
    return (
      <ContextMenu key={target ? 'screen:' + target.id : 'current'} onOpenChange={onOpenChange} modal={false}>
        <ContextMenuTrigger asChild>{button}</ContextMenuTrigger>
        <ContextMenuContent
          data-native-view-occluder="" data-sunshine-display-menu=""
          className="max-w-72 shadow-none" style={{ animation: 'none' }}
        >
          <ContextMenuLabel className="whitespace-normal break-words text-xs">{detail}</ContextMenuLabel>
          <ContextMenuSeparator />
          {target && <ContextMenuItem className="whitespace-normal break-words" disabled={busy} onSelect={() => configure({ displayId: target.id })}>
            <Monitor size={14} className="mr-2 shrink-0" /><span className="min-w-0">{text('切换到', 'Switch to ') + target.name}</span>
          </ContextMenuItem>}
          <ContextMenuItem onSelect={onOpenPanel}>
            <MonitorCog size={14} className="mr-2" />
            {!target && inventory?.scales?.length ? text('屏幕管理与缩放', 'Manage displays and scaling') : manage}
          </ContextMenuItem>
          {!target && <ContextMenuItem onSelect={onMove}>
            {detached ? <ArrowDownLeft size={14} className="mr-2" /> : <MonitorUp size={14} className="mr-2" />}
            {detached ? text('合并到主窗口', 'Return to main window') : text('移动到独立窗口', 'Move to new window')}
          </ContextMenuItem>}
        </ContextMenuContent>
      </ContextMenu>
    );
  }

  const menuButton = (
    <Button type="button" size="sm" variant="ghost" aria-label={manage} disabled={!playing}
      title={[output?.name ?? liveCapture, manage].filter(Boolean).join(' · ')} onClick={onOpenPanel}
      className={cn('h-7 gap-1 px-1.5 text-xs focus-visible:ring-2 focus-visible:ring-ring',
        output && playing && (detached ? '@min-[78rem]:hidden' : '@4xl:hidden'))}>
      <Monitor size={14} />
      <span className="hidden @min-[38rem]:inline">{current}</span>
      <ChevronDown size={12} className="hidden @min-[38rem]:inline" />
    </Button>
  );

  if (!playing) return menuButton;
  const compactMenu = withMenu(menuButton, output?.name || liveCapture || current);
  if (!output) return compactMenu;

  return (
    <div role="group" aria-label={text('远端屏幕', 'Remote displays')} className="flex shrink-0 items-center">
      {compactMenu}
      <div className={cn("hidden items-center gap-0.5", detached ? "@min-[78rem]:flex" : "@4xl:flex")}>
        {active.map((display, index) => {
          const here = display.id === output.id;
          // Leave space for one alternate and an overflow entry on wide setups.
          if (!here && (fixed || index !== (selected === 0 ? 1 : 0))) return null;
          const name = label(display.number ?? index + 1);
          const detail = [
            display.name, display.primary && text('主屏', 'Primary'), display.isVirtual && text('虚拟屏', 'Virtual'),
            display.width && display.height && display.width + ' × ' + display.height,
          ].filter(Boolean).join(' · ');
          return withMenu(
            <Button type="button" variant="ghost" size="sm" aria-pressed={here} aria-label={name}
              disabled={busy && !here} title={detail}
              onClick={() => here ? onOpenPanel() : configure({ displayId: display.id })}
              className={cn('h-7 gap-1 px-1.5 text-xs focus-visible:ring-2 focus-visible:ring-ring',
                here && 'bg-primary/10 text-primary hover:bg-primary/15 hover:text-primary')}>
              {here && <Check size={13} />}{name}
              {display.isVirtual && active.length <= 2 && <span className="text-[11px]">{text('虚拟', 'Virtual')}</span>}
            </Button>,
            detail, here ? undefined : { id: display.id, name },
          );
        })}
        {!fixed && active.length > 2 && <Button type="button" variant="ghost" size="icon" className={iconButton}
          title={manage} aria-label={text('其他屏幕', 'Other displays')} onClick={onOpenPanel}>···</Button>}
        {canRequestVirtual && (
          <Button type="button" variant="ghost" size="icon" className={iconButton} disabled={busy}
            title={newDisplay} aria-label={newDisplay}
            onClick={() => configure({ displayId: VIRTUAL_SECONDARY_ID })}>
            <Plus size={15} />
          </Button>
        )}
        {returnTarget && (
          <Button type="button" variant="ghost" size="icon" className={iconButton} disabled={busy}
            title={back} aria-label={back} onClick={() => configure({ displayId: returnTarget })}>
            <CornerUpLeft size={14} />
          </Button>
        )}
      </div>
    </div>
  );
}
