import React from 'react';
import { useI18n } from '../../application/i18n/I18nProvider';
import type { ExternalMcpActivation } from '../../application/state/useExternalMcpToggleState';
import { cn } from '../../lib/utils';

interface ExternalMcpActivationPickerProps {
  value: ExternalMcpActivation;
  applying: boolean;
  onChange: (value: ExternalMcpActivation) => void;
  className?: string;
}

export const ExternalMcpActivationPicker: React.FC<ExternalMcpActivationPickerProps> = ({
  value, applying, onChange, className,
}) => {
  const { t } = useI18n();
  const groupId = React.useId();
  const options = [
    { value: 'off', label: t('ai.externalMcp.mode.off') },
    { value: 'temporary', label: t('ai.externalMcp.mode.temporary') },
    { value: 'persistent', label: t('ai.externalMcp.mode.persistent') },
  ] as const;
  return (
    <div
      role="radiogroup"
      aria-label={t('ai.externalMcp.title')}
      aria-busy={applying}
      className={cn('flex gap-0.5 rounded-lg bg-muted/60 p-0.5', className)}
    >
      {options.map(option => (
        <label key={option.value} className={cn('flex grow', applying ? 'cursor-wait opacity-60' : 'cursor-pointer')}>
          <input
            className="peer sr-only"
            type="radio"
            name={groupId}
            value={option.value}
            checked={value === option.value}
            disabled={applying}
            onChange={() => onChange(option.value)}
          />
          <span className={cn(
            'flex min-h-7 flex-1 items-center justify-center rounded-md px-2 py-1 text-center text-xs font-medium',
            'peer-focus-visible:ring-2 peer-focus-visible:ring-ring',
            value === option.value
              ? 'bg-background text-foreground shadow-sm'
              : 'text-muted-foreground hover:text-foreground',
          )}>
            {option.label}
          </span>
        </label>
      ))}
    </div>
  );
};
