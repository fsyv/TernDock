import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '../../ui/dialog';
import { Button } from '../../ui/button';
import type { usePluginManager } from '../../../application/state/usePluginManager';
import type { StandbyInfo } from './SettingsHostTab';

const groups = [
  ['控制', 'Control', ['input', 'assistant', 'gamepad', 'power']],
  ['画面与声音', 'Video and audio', ['applications', 'virtualDisplays', 'audio', 'microphone']],
  ['数据', 'Data', ['clipboard', 'images', 'files']],
  ['隐私', 'Privacy', ['curtain', 'privacy']],
  ['连接与设备', 'Network and devices', ['lan', 'discovery', 'wake', 'standby']],
] as const;
const names: Record<string, [string, string]> = {
  lan: ['局域网连接', 'LAN access'], input: ['键鼠输入', 'Keyboard and mouse'],
  audio: ['音频', 'Audio'], clipboard: ['剪贴板', 'Clipboard'],
  gamepad: ['手柄', 'Gamepad'], assistant: ['助手控制', 'Assistant control'],
  standby: ['开机待命', 'Standby service'], images: ['剪贴板图片', 'Clipboard images'],
  files: ['文件传输', 'File transfer'], microphone: ['麦克风转发', 'Microphone forwarding'],
  applications: ['应用窗口', 'Application windows'], virtualDisplays: ['虚拟显示器', 'Virtual displays'],
  power: ['电源管理（睡眠、重启、关机）', 'Power controls (sleep, restart, shutdown)'],
  curtain: ['遮蔽被控端物理屏幕', 'Cover physical displays'],
  privacy: ['仅采集 TD 虚拟屏', 'Restrict capture to TD virtual displays'],
  discovery: ['局域网发现', 'LAN discovery'], wake: ['网络唤醒', 'Wake on LAN'],
};

export function CapabilityReview({ capabilities, previous, zh }: {
  capabilities: readonly string[]; previous?: readonly string[]; zh: boolean;
}) {
  const extra = capabilities.filter(key => !groups.some(([, , keys]) => (keys as readonly string[]).includes(key)));
  return <div className="space-y-2 text-sm">
    <p>{zh ? '扩展以当前用户身份运行本机程序，拥有该用户的系统权限。请确认你信任发布者。'
      : 'This runs a native program with your user privileges. Only continue if you trust the publisher.'}</p>
    <p className="font-medium">{zh ? '扩展声明的能力' : 'Declared capabilities'}</p>
    <dl className="space-y-2 rounded-lg bg-muted/60 p-3">
      {[...groups, ['其他', 'Other', extra] as const].map(([cn, en, keys]) => {
        const values = keys.filter(key => capabilities.includes(key));
        if (!values.length) return null;
        return <div key={en} className="flex flex-wrap gap-2">
          <dt className="min-w-20 text-muted-foreground">{zh ? cn : en}</dt>
          <dd className="flex flex-1 flex-wrap gap-1">
            {values.map(key => <span key={key} className="rounded border bg-background px-1.5 text-xs leading-5">
              {names[key]?.[zh ? 0 : 1] ?? key}
              {previous && !previous.includes(key) && <strong className="ml-1 text-primary">{zh ? '新增' : 'New'}</strong>}
            </span>)}
          </dd>
        </div>;
      })}
    </dl>
    <p className="text-muted-foreground">{zh
      ? '手动确认时默认仅观看。使用访问密码连接时，权限由被控端设置。已配对设备保留原有权限。'
      : 'Manual approval defaults to viewing only. Password access uses the host’s settings. Paired devices keep their permissions.'}</p>
  </div>;
}

export function PackageReview({ manager, zh }: { manager: ReturnType<typeof usePluginManager>; zh: boolean }) {
  const review = manager.reviewPackage;
  const manifest = review?.preview.manifest;
  const entry = manifest?.main.native;
  if (!review || !entry || !manifest) return null;
  const old = manager.plugins.find(p => p.id === manifest.id);
  const changing = old && old.archiveSha256 !== review.preview.archiveSha256;
  return <Dialog open onOpenChange={open => { if (!open && !manager.busy) review.cancel(); }}>
    <DialogContent data-host-security-surface="" className="flex max-h-[90dvh] max-w-lg flex-col overflow-hidden">
      <DialogHeader><DialogTitle>{zh ? '核对桌面扩展' : 'Review desktop extension'}</DialogTitle></DialogHeader>
      <div className="min-h-0 overflow-y-auto space-y-3">
        <p className="break-words text-sm">{manifest.name} · {manifest.publisher} · {changing && old.activeVersion + ' → '}{manifest.version}</p>
        {changing && old.enabled && <p role="alert" className="text-sm">
          {zh ? '更换版本会结束此扩展的当前连接。安装后需重新启用。' : 'Updating ends current sessions. Enable the extension again after installation.'}</p>}
        <CapabilityReview capabilities={entry.capabilities} previous={old?.manifest?.main.native?.capabilities} zh={zh} />
      </div>
      <DialogFooter>
        <Button variant="outline" disabled={manager.busy} onClick={review.cancel}>{zh ? '取消' : 'Cancel'}</Button>
        <Button disabled={!manager.statusKnown || manager.busy} onClick={() => void review.confirm()}>{zh ? '确认安装' : 'Install'}</Button>
      </DialogFooter>
    </DialogContent>
  </Dialog>;
}

export function standbyNotice(info: StandbyInfo | undefined, zh: boolean) {
  const status = info?.standby;
  if (status === 'notInstalled') return { removable: false, label: zh ? '此电脑未安装 Windows 待命服务。' : 'No Windows standby service is installed.' };
  if (info?.standbyOwned === false) return { removable: false, label: zh ? '同名服务不属于 TD Host，不会更改。' : 'A different service uses this name. It will not be modified.' };
  if (!status || info?.standbyOwned !== true) return { removable: false, label: zh
    ? '无法确认待命服务状态或归属。如已安装，服务将保留。' : 'Cannot verify service status or ownership. Any existing service will be left in place.' };
  const state = status === 'stopped' ? (zh ? '已停止' : 'stopped') : status === 'starting' ? (zh ? '正在启动' : 'starting') : (zh ? '正在运行' : 'running');
  return { removable: true, label: zh ? 'Windows 待命服务' + state + '，默认保留。' : 'The Windows standby service is ' + state + ' and will be kept by default.' };
}
