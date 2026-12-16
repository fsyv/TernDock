import { Copy, Minus, Square, X } from 'lucide-react';
import { useEffect, useState } from 'react';
import { useWindowControls } from '../../application/state/useWindowControls';
import { usesSunshineWebInput } from '../../infrastructure/sunshine/availability';
import { cn } from '../../lib/utils';
import { useSunshineText } from './useSunshineText';

export function SunshineWindowControls({ onClose }: { onClose: () => void }) {
  const text = useSunshineText();
  const mac = usesSunshineWebInput();
  const { minimize, maximize, onMaximizeChanged } = useWindowControls();
  const [maximized, setMaximized] = useState(false);
  useEffect(() => onMaximizeChanged(setMaximized), [onMaximizeChanged]);
  const actions = {
    minimize: { label: text('最小化', 'Minimize'), icon: Minus, run: minimize, color: 'bg-[#ffbd44]' },
    maximize: { label: maximized ? text('还原窗口', 'Restore window') : text('最大化', 'Maximize'),
      icon: maximized ? Copy : Square, run: maximize, color: 'bg-[#28c840]' },
    close: { label: text('关闭窗口并断开连接', 'Close window and disconnect'), icon: X, run: onClose, color: 'bg-[#ff5f57]' },
  };
  const keys = mac ? ['close', 'minimize', 'maximize'] as const : ['minimize', 'maximize', 'close'] as const;
  return (
    <div data-sunshine-window-controls className={cn('app-no-drag flex shrink-0 items-center',
      mac ? 'group order-first mr-1' : 'ml-1 border-l border-border/70 pl-1')}>
      {keys.map(key => {
        const { label, icon: Icon, run, color } = actions[key];
        return <button key={key} type="button" title={label} aria-label={label}
          onClick={() => void run()}
          className={cn('grid h-7 place-items-center rounded-md focus-visible:ring-2 focus-visible:ring-ring',
            mac ? 'w-5' : 'w-8 @min-[50rem]:w-10', !mac && (key === 'close'
              ? 'hover:bg-red-600 hover:text-white' : 'hover:bg-accent hover:text-accent-foreground'))}>
          {mac ? <span className={cn('grid size-3 place-items-center rounded-full text-black/70', color)}>
            <Icon className="opacity-0 group-hover:opacity-100" size={9} strokeWidth={2.5} />
          </span> : <Icon size={key === 'close' ? 15 : 12} strokeWidth={1.6} />}
        </button>;
      })}
    </div>
  );
}

/** Always leave a usable title bar while a detached stream has no video. */
export function SunshineWaitingBar({ title, onClose }: { title: string; onClose: () => void }) {
  return <div className="app-drag z-20 flex h-10 shrink-0 items-center gap-2 border-b border-border/60 bg-background px-2 text-xs text-foreground select-none">
    <span className="min-w-0 flex-1 truncate">{title}</span>
    <SunshineWindowControls onClose={onClose} />
  </div>;
}
