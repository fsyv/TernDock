import { Plus, RefreshCw, Trash2 } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { useI18n } from '../../application/i18n/I18nProvider';
import { compatibleLayout, loadLayoutPreset, maxLayoutScreens, screenRequest, validScreen, type DisplayLayout, type LayoutRequest, type Screen } from '../../domain/nativeWorkspace';
import { localStorageAdapter } from '../../infrastructure/persistence/localStorageAdapter';
import { SunshineSelect } from '../sunshine/SunshineSelect';
import { Button } from '../ui/button';
import { Input } from '../ui/input';
import { Switch } from '../ui/switch';

type Preset = { name: string; screens: Screen[] };
function presets(key: string): Preset[] {
  try {
    const items: unknown = JSON.parse(localStorageAdapter.readString(key) ?? '[]');
    return Array.isArray(items) ? items.slice(0, 12).filter(item => item && typeof item.name === 'string'
      && item.name.length <= 48 && Array.isArray(item.screens) && item.screens.length <= maxLayoutScreens && item.screens.every(validScreen)) : [];
  } catch {
    return [];
  }
}

function ScreenMap({ screens, active, onActivate }: {
  screens: Screen[]; active?: string; onActivate: (id: string) => void;
}) {
  if (!screens.length || !screens.every(validScreen)) return null;
  const left = Math.min(...screens.map(s => s.x));
  const top = Math.min(...screens.map(s => s.y));
  const w = Math.max(...screens.map(s => s.x + s.width)) - left;
  const h = Math.max(...screens.map(s => s.y + s.height)) - top;
  const scale = Math.min(320 / w, 120 / h);
  return <div className="flex justify-center rounded-lg bg-muted p-2">
    <div className="relative max-w-full" style={{ width: scale * w, height: scale * h }}>
      {screens.map((screen, i) => <button type="button" key={screen.id} aria-pressed={screen.id === active}
        className="absolute overflow-hidden rounded border-2 border-background bg-secondary font-medium aria-pressed:bg-primary aria-pressed:text-primary-foreground"
        style={{ left: ((screen.x - left) / w) * 100 + '%', top: ((screen.y - top) / h) * 100 + '%',
          width: (screen.width / w) * 100 + '%', height: (screen.height / h) * 100 + '%' }}
        onClick={() => onActivate(screen.id)}>{i + 1}{screen.primary && ' ★'}</button>)}
    </div>
  </div>;
}

export function NativeDisplayLayout({ layout, layoutKey, privateAllowed, physicalAllowed, onRequest }: {
  layout?: DisplayLayout;
  layoutKey: string;
  privateAllowed: boolean;
  physicalAllowed: boolean;
  onRequest: (request: LayoutRequest) => Promise<void>;
}) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const t = (cn: string, en: string) => zh ? cn : en;
  const key = 'terndock.display-presets.v1.' + layoutKey;
  const [saved, setSaved] = useState(() => presets(key));
  const [name, setName] = useState('');
  const [draft, setDraft] = useState<Screen[]>();
  const [selected, select] = useState<string>();
  const [message, setMessage] = useState('');
  const [pending, setPending] = useState<LayoutRequest['action']>();
  const requested = useRef(false);
  const previous = useRef(layout);
  const screens = draft ?? layout?.screens ?? [];
  const current = screens.find(s => s.id === selected) ?? screens[0];
  const ready = !!layout && !pending;
  const remaining = Math.max(0, (layout?.available ?? (layout?.canCreate ? 1 : 0))
    - screens.filter(screen => screen.id.startsWith('new:')).length);
  const locked = !current?.virtual && !physicalAllowed;
  async function run(command: LayoutRequest) {
    setPending(command.action);
    setMessage('');
    try {
      await onRequest(command);
    } catch {
      setPending(undefined);
      setMessage(t('无法执行。请检查授权并刷新屏幕列表。', 'Check access and refresh the display list.'));
    }
  }
  useEffect(() => {
    // All sibling views share snapshots. A read or a privacy toggle in a
    // different window must not discard edits or acknowledge an in-flight apply.
    const old = previous.current;
    previous.current = layout;
    const changed = !old || !layout || old.revision !== layout.revision
      || JSON.stringify(old.screens) !== JSON.stringify(layout.screens);
    if (changed) setDraft(undefined);
    setPending(action => changed || layout?.error || action === 'read' || layout?.revision === undefined
      ? undefined : action);
  }, [layout]);
  useEffect(() => {
    if (requested.current) return;
    requested.current = true;
    void run({ action: 'read' });
  });
  useEffect(() => {
    if (!pending) return;
    const timeout = window.setTimeout(() => {
      setPending(undefined);
      setMessage(t('未收到主机确认，请刷新后检查实际布局。', 'No response. Refresh to check the active layout.'));
    }, 15000);
    return () => window.clearTimeout(timeout);
  }, [pending, zh]);
  const change = (patch: Partial<Screen>) =>
    setDraft(screens.map(s => s.id === current?.id ? { ...s, ...patch } : s));
  function addScreen() {
    let sequence = 1;
    while (screens.some(s => s.id === 'new:' + sequence)) sequence++;
    const id = 'new:' + sequence;
    const next: Screen = { id, virtual: true, private: false, primary: !screens.length, width: 1920, height: 1080, rotation: 0,
      x: Math.max(0, ...screens.map(screen => screen.x + screen.width)), y: 0, fps: 60, dpi: 100 };
    setDraft([...screens, next]);
    select(id);
  }
  const compatible = (items: Screen[]) => !!layout && compatibleLayout(items, layout, privateAllowed, physicalAllowed);
  function store(next: Preset[]) {
    if (localStorageAdapter.writeString(key, JSON.stringify(next))) {
      setSaved(next);
      setName('');
    } else setMessage(t('无法保存本地布局。', 'Cannot save the local preset.'));
  }
  const valid = compatible(screens);
  const fields = [
    ['width', t('宽度', 'Width'), 64, current?.id.startsWith('new:') ? 8192 : 16384],
    ['height', t('高度', 'Height'), 64, current?.id.startsWith('new:') ? 8192 : 16384],
    ['x', t('横坐标', 'X'), -32768, 32767], ['y', t('纵坐标', 'Y'), -32768, 32767],
    ['fps', t('刷新率 (Hz)', 'Refresh rate (Hz)'), 1, current?.id.startsWith('new:') ? 240 : 1000],
    ['dpi', t('缩放 (%)', 'Scale (%)'), 100, 500],
  ] as const;
  return <div className="space-y-3 p-3 text-xs">
    <div className="flex flex-wrap gap-1">
      <Button type="button" size="sm" variant="outline" disabled={!!pending} onClick={() => void run({ action: 'read' })}>
        <RefreshCw size={13} />{t('刷新', 'Refresh')}
      </Button>
      {layout?.canCreate && <Button type="button" size="sm" variant="outline" disabled={!ready || !remaining || screens.length >= maxLayoutScreens || !screens.every(validScreen)} onClick={addScreen}>
        <Plus size={13} />{t('添加虚拟屏', 'Add virtual display')}
      </Button>}
    </div>
    {layout?.canCreate && <p className="text-muted-foreground">{t('还可添加', 'Available slots')} {remaining}{zh ? ' 块虚拟屏' : ''}</p>}
    {pending && <p role="status">{t('正在等待主机确认…', 'Waiting for host…')}</p>}
    {layout && !layout.canCreate && !pending && !layout.error && <p className="text-muted-foreground">
      {t('暂时不能添加虚拟屏。请检查被控电脑是否已回到本机桌面、是否有兼容的已签名驱动及空闲接口。',
        'To add a virtual display, check the host’s local desktop, signed display driver and available connectors.')}
    </p>}
    {(message || layout?.error) && <p role="alert" className="break-words text-destructive">{message || layout?.error}</p>}
    <ScreenMap screens={screens} active={current?.id} onActivate={select} />
    {current && <fieldset className="min-w-0 space-y-2" disabled={!ready}>
      <SunshineSelect label={t('当前屏幕', 'Selected display')} value={current.id} disabled={!ready}
        onChange={value => select(value)} className="w-full"
        options={screens.map((s, i) => [s.id, (i + 1) + ' · ' + (s.virtual ? t('虚拟屏', 'Virtual') : t('物理屏', 'Physical'))
          + (s.primary ? t(' · 主屏', ' · Primary') : '')] as const)} />
      {locked && <p className="text-muted-foreground">{t('修改物理屏幕需要键鼠控制权限。', 'Editing a physical screen requires input access.')}</p>}
      <div className="grid grid-cols-2 gap-2">
        {fields.map(([field, label, min, max]) => <label key={field} className="space-y-1">
          <span>{label}</span>
          <Input type="number" className="h-8 text-xs" min={min} max={max} step={1}
            disabled={locked || current.primary && (field === 'x' || field === 'y')}
            value={Number.isFinite(current[field]) ? current[field] : ''}
            onChange={e => change({ [field]: e.target.valueAsNumber })} />
        </label>)}
      </div>
      <div className="flex items-center justify-between">
        {t('旋转角度', 'Rotation')}
        <SunshineSelect label={t('旋转角度', 'Rotation')} value={String(current.rotation)} disabled={!ready || locked}
          options={['0', '90', '180', '270'].map(value => [value, value + '°'] as const)}
          onChange={value => change({ rotation: Number(value) as Screen['rotation'],
            ...(Number(value) % 180 !== current.rotation % 180 && { width: current.height, height: current.width }) })} />
      </div>
      {privateAllowed && current.virtual && <>
        <label className="flex items-center justify-between gap-2">
          {t('独立虚拟屏', 'Private virtual display')}
          <Switch checked={current.private} onCheckedChange={value => change({ private: value })} />
        </label>
        <p className="text-muted-foreground">{t('仅共享选中的独立虚拟屏，其他远程视图可能关闭。物理显示器仍会正常显示。', 'Only private displays will be shared. Other views may close. Physical displays remain visible.')}</p>
      </>}
      {current.virtual && !current.primary && <Button type="button" variant="outline" size="sm"
        onClick={() => setDraft(screens.filter(s => s.id !== current.id))}>
        <Trash2 size={13} />{t('移除此虚拟屏', 'Remove virtual display')}
      </Button>}
    </fieldset>}
    <p className="text-muted-foreground">
      {t('更改会影响远端桌面，画面可能短暂中断。断开后由主机恢复布局。', 'Changes affect the remote desktop and may interrupt video. The host restores the layout on disconnect.')}
    </p>
    {draft && !valid && <p role="alert" className="text-destructive">{t('屏幕不能重叠。请检查尺寸、坐标和主机权限。', 'Screens cannot overlap. Check sizes, positions and access.')}</p>}
    <div className="flex flex-wrap gap-2">
      <Button type="button" size="sm" disabled={!ready || !draft || !valid}
        onClick={() => void run({ action: 'apply', revision: layout?.revision, screens: screens.map(screenRequest) })}>{t('应用布局', 'Apply layout')}</Button>
      <Button type="button" size="sm" variant="outline" disabled={!ready}
        onClick={() => void run({ action: 'restore' })}>{t('还原连接前布局', 'Restore original layout')}</Button>
    </div>
    <details className="border-t pt-2">
      <summary className="cursor-pointer">{t('本机保存的布局', 'Local presets')}</summary>
      <div className="my-2 flex gap-1">
        <Input value={name} maxLength={48} placeholder={t('布局名称', 'Preset name')} className="h-8 text-xs"
          onChange={e => setName(e.target.value)} />
        <Button type="button" size="sm" disabled={!ready || !valid || !name.trim() || saved.length >= 12 || saved.some(p => p.name === name.trim())}
          onClick={() => store([...saved, { name: name.trim(), screens }])}>{t('保存', 'Save')}</Button>
      </div>
      {saved.map(preset => layout ? { ...preset, screens: loadLayoutPreset(preset.screens, layout) } : preset).map((preset, index) => <div key={index} className="flex items-center gap-1">
        <bdi className="min-w-0 flex-1 truncate">{preset.name}</bdi>
        <Button size="sm" type="button" variant="ghost" disabled={!ready || !compatible(preset.screens)}
          onClick={() => setDraft(preset.screens)}>{compatible(preset.screens) ? t('载入', 'Load') : t('不兼容', 'Unavailable')}</Button>
        <Button type="button" size="icon" variant="ghost" aria-label={t('删除布局', 'Delete preset') + ' ' + preset.name}
          onClick={() => store(saved.filter((_, i) => i !== index))}><Trash2 size={13} /></Button>
      </div>)}
    </details>
  </div>;
}
