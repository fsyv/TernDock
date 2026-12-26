import { useRef } from 'react';
import { cn } from '../../lib/utils';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '../ui/select';

interface Props {
  label: string;
  displayValue?: string;
  description?: string;
  value: string | null;
  options: ReadonlyArray<readonly [string, string]>;
  onChange: (value: string, trigger: HTMLButtonElement | null) => void;
  onOpenChange?: (open: boolean) => void;
  disabled?: boolean;
  className?: string;
}

// Radix reserves the empty string for an unselected control. An empty display
// ID, however, is Sunshine's real "Automatic" choice. Prefix every ID so that
// even arbitrary host-provided IDs round-trip without colliding with it.
export function SunshineSelect({ label, value, displayValue, description, options, onChange, onOpenChange, disabled, className }: Props) {
  const trigger = useRef<HTMLButtonElement>(null);
  return (
    <Select
      value={value === null ? '' : 'v:' + value}
      disabled={disabled}
      onOpenChange={onOpenChange}
      onValueChange={next => {
        // A Radix form mirror can briefly emit an empty value while a newly
        // entered resolution or FPS is added to the list. Only apply choices
        // that are still present, otherwise the custom value is reset to 0.
        const choice = options.find(([id]) => 'v:' + id === next);
        if (choice && choice[0] !== value) onChange(choice[0], trigger.current);
      }}
    >
      <SelectTrigger
        ref={trigger}
        aria-label={label}
        title={description}
        aria-description={description}
        className={cn(
          'app-no-drag h-8 w-full min-w-0 gap-1 border-border/60 px-2 py-0 text-xs font-medium text-foreground',
          'hover:border-primary/50 focus-visible:ring-2 focus-visible:ring-ring',
          className,
        )}
      >
        {/* Radix portals the selected item into an empty value. A distinct
            node prevents stale portal cleanup from erasing a live override. */}
        {displayValue ? <span className="truncate">{displayValue}</span> : <SelectValue placeholder="—" />}
      </SelectTrigger>
      <SelectContent
        align="end"
        collisionPadding={8}
        sideOffset={4}
        style={{ translate: 'none' }}
        data-native-view-occluder=""
        data-sunshine-select=""
        className="app-no-drag shadow-none max-h-[min(20rem,var(--radix-select-content-available-height))] max-w-[calc(100vw-1rem)]"
        onCloseAutoFocus={event => {
          // Custom resolution / frame rate opens its own dialog. Do not let
          // the select's deferred focus restoration steal the first input.
          if (document.querySelector('[data-sunshine-custom][data-state="open"]')) event.preventDefault();
        }}
      >
        {description && <div className="max-w-56 whitespace-normal px-2 py-1.5 text-xs text-muted-foreground">{description}</div>}
        {options.map(([id, name]) => (
          <SelectItem key={id} value={'v:' + id} className="max-w-[min(24rem,calc(100vw-1.5rem))] break-words text-xs">
            {name}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}
