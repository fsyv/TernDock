import { exchanges, extraGrant, features, hasExtra, streamDirections, type ExtendedGrant } from '../../domain/nativeGrants';

const labels = {
  clipboard: ['剪贴板文本', 'Clipboard text'],
  images: ['剪贴板图片', 'Clipboard images'],
  files: ['文件', 'Files'],
  applications: ['查看和打开应用窗口', 'List and open app windows'],
  microphone: ['将控制端麦克风传到被控端', 'Forward viewer microphone to host'],
  virtualDisplays: ['管理虚拟显示器', 'Manage virtual displays'],
  power: ['允许睡眠、重启和关机', 'Allow sleep, restart and shutdown'],
  curtain: ['暂时遮蔽所有物理屏幕', 'Allow covering all physical displays on the host'],
  privacy: ['仅采集指定的 TD 虚拟屏（物理屏仍显示）', 'Capture only selected TD virtual displays (physical displays stay visible)'],
  toHost: ['发到被控端', 'To host'],
  toViewer: ['发到控制端', 'To viewer'],
} as const;

export function extraLabels(value: ExtendedGrant, zh: boolean): string[] {
  const n = zh ? 0 : 1;
  return [
    ...features.filter(key => value[key]).map(key => labels[key][n]),
    ...exchanges.flatMap(key => streamDirections.filter(dir => value[key][dir]).map(dir => labels[key][n] + ' → ' + labels[dir][n])),
  ];
}

export function NativeGrantOptions({ allowed, value, onChange, zh }: {
  allowed: ExtendedGrant;
  value: ExtendedGrant;
  onChange: (value: ExtendedGrant) => void;
  zh: boolean;
}) {
  if (!hasExtra(allowed)) return null;
  const n = zh ? 0 : 1;
  const toggle = 'size-4 cursor-pointer accent-primary disabled:cursor-default';
  return <div className="space-y-2 text-xs">
    {exchanges.some(key => streamDirections.some(dir => allowed[key][dir])) && (
      <div className="grid grid-cols-[1fr_auto_auto] items-center gap-x-3 gap-y-2 rounded-md border p-2">
        <span>{zh ? '传输方向' : 'Allow transfer'}</span>
        {streamDirections.map(dir => <span key={dir}>{labels[dir][n]}</span>)}
        {exchanges.map(key => !streamDirections.some(dir => allowed[key][dir]) ? null : [
          <span key={key}>{labels[key][n]}</span>,
          ...streamDirections.map(dir => <span key={key + dir} className="flex justify-center">
            {allowed[key][dir] ? <input type="checkbox" className={toggle}
              aria-label={labels[key][n] + ' · ' + labels[dir][n]}
              checked={value[key][dir]}
              onChange={event => onChange({ ...value, [key]: { ...value[key], [dir]: event.target.checked } })} /> : '—'}
          </span>),
        ])}
      </div>
    )}
    {features.map(key => allowed[key] && <label key={key}
      className="flex min-h-7 items-center justify-between gap-2 has-[:disabled]:text-muted-foreground">
      {labels[key][n]}
      <input type="checkbox" className={toggle} checked={!!value[key]}
        disabled={key === 'privacy' && !value.virtualDisplays}
        onChange={e => onChange(extraGrant({ ...value, [key]: e.target.checked }))} />
    </label>)}
  </div>;
}
