import { useState } from 'react';
import { ExternalLink, Gamepad2, Mic, Monitor, RefreshCw } from 'lucide-react';
import { useApplicationBackend } from '../../../application/state/useApplicationBackend';
import { useDisplayDriver } from '../../../application/state/useNativeDeviceChecks';
import type { HostSnapshot } from '../../../domain/nativeHost';
import type { MicrophoneOutput } from '../../../domain/nativeWorkspace';
import { SunshineSelect } from '../../sunshine/SunshineSelect';
import { Button } from '../../ui/button';
import { SettingCard, SettingRow, SettingsSection } from '../settings-ui';

// Static publisher URLs only. Plugins and network peers must never supply a
// driver link. Installing a driver remains a local Windows admin decision.
const publishers = {
  RustDeskIddDriver: 'https://github.com/rustdesk-org/RustDeskIddDriver',
  ViGEmBus: 'https://github.com/nefarius/ViGEmBus/releases',
  'VB-CABLE': 'https://vb-audio.com/Cable/',
};

function DriverHelp({ driver, zh, children }: {
  driver: keyof typeof publishers; zh: boolean; children: string;
}) {
  const { openExternal } = useApplicationBackend();
  const [failed, setFailed] = useState(false);
  const url = publishers[driver];
  return <details className="mt-1">
    <summary className="cursor-pointer text-foreground">{zh ? '配置说明' : 'Setup guide'} · {driver}</summary>
    <p className="mt-1">{children}</p>
    <p>{zh ? '安装时请核对 Windows 签名，完成后重新检测。' : 'Check the Windows signature before installing, then check devices again.'}</p>
    <Button type="button" variant="link" className="h-auto px-0 text-xs" title={url} onClick={() => {
      setFailed(false);
      void openExternal(url).catch(() => setFailed(true));
    }}>
      {driver} {zh ? '项目页面' : 'project page'} <ExternalLink aria-hidden size={12} />
    </Button>
    {failed && <p role="alert" className="select-text break-all">{zh ? '请在浏览器中打开 ' : 'Open in a browser '}{url}</p>}
  </details>;
}

interface Props {
  anchorId: string;
  zh: boolean;
  snapshot: HostSnapshot;
  capabilities: readonly string[];
  tdHost: boolean;
  busy: boolean;
  connected: boolean;
  microphone?: MicrophoneOutput;
  refresh: () => void;
  onMicrophone: (endpoint: string) => void;
}

export function HostDeviceSetup({ anchorId, zh, snapshot, capabilities, tdHost, connected, busy, microphone, refresh, onMicrophone }: Props) {
  const t = (cn: string, en: string) => zh ? cn : en;
  const display = snapshot.virtualDisplayStatus;
  const pads = snapshot.gamepadAvailable;
  const { stage, result } = useDisplayDriver(zh, refresh);
  const hasMic = capabilities.includes('microphone');
  if (display == null && pads == null && !hasMic && !capabilities.includes('virtualDisplays') && !capabilities.includes('gamepad')) return null;
  const outputs = [...new Set(microphone?.outputs ?? [])];
  const endpoint = microphone?.endpoint ?? '';
  const missing = !!endpoint && !outputs.includes(endpoint);
  const ready = t('可用', 'Ready');
  const unknown = t('未检测', 'Not checked');
  const status = (label: string) => <span className="inline-flex items-center gap-1.5 text-xs">
    <span aria-hidden className={'size-2 rounded-full ' + (label === ready ? 'bg-emerald-500' : 'bg-muted-foreground/60')} />
    {label}
  </span>;
  const row = 'flex-wrap [&>div:first-child]:basis-48 [&>div:last-child]:max-w-full';
  const displayState = {
    ready: ready,
    rdp: t('RDP 连接中', 'RDP session'),
    locked: t('已锁定', 'Locked'),
    unavailable: t('不可用', 'Unavailable'),
  };
  const driverStatus: Record<string, string> = {
    pending: t('正在添加驱动…', 'Adding driver…'),
    staged: t('驱动已添加。若仍不可用，请检查显示接口。', 'Driver added. Check available connectors if the display is still unavailable.'),
    restart: t('Windows 需要重启才能使用此驱动。', 'Windows needs a restart to use this driver.'),
    path: t('请选择已解压到本机磁盘的 INF 文件。', 'Choose an extracted INF file on a local drive.'),
    signature: t('请使用通过 Windows WHQL 验证的完整驱动包。', 'Choose a complete WHQL-signed driver package.'),
    model: t('该驱动不适用于 RustDeskIddDriver。', 'This package is not a compatible RustDeskIddDriver.'),
    busy: t('已有驱动安装窗口。', 'A driver setup dialog is already open.'),
    unavailable: t('请先断开连接并解锁 TernDock。', 'Disconnect and unlock TernDock first.'),
  };
  return <SettingsSection anchorId={anchorId} title={t('设备与驱动', 'Devices and drivers')}
    actions={!connected && <Button type="button" size="sm" variant="ghost" disabled={busy || result === 'pending'} onClick={refresh}>
      <RefreshCw aria-hidden size={14} />{t('重新检测', 'Check again')}
    </Button>}>
    <SettingCard divided>
      {(display != null || capabilities.includes('virtualDisplays')) &&
        <SettingRow className={row} leading={<Monitor size={16} />} label={t('虚拟显示器', 'Virtual displays')}
          description={display === 'ready'
            ? t('连接后，在控制端的「屏幕布局」添加扩展屏。', 'Add displays in Screen layout on the viewer.')
            : display === 'rdp' ? t('切回本机桌面后再添加扩展屏。', 'Switch to the local desktop to add displays.')
            : display === 'locked' ? t('解锁 Windows 后重新检测。', 'Unlock Windows and check again.')
            : display === 'unavailable' && <>
              {t('检查驱动和可用的显示接口。', 'Check the display driver and available connectors.')}
              {tdHost && <DriverHelp zh={zh} driver="RustDeskIddDriver">
                {t('解压完整的 WHQL 签名驱动包，点击「添加驱动」并选择 INF 文件。已安装时无需重复添加。', 'Extract the complete WHQL-signed package. Choose Add driver and select its INF. Skip this if already installed.')}
              </DriverHelp>}
              {tdHost && result && <p role="status" className="mt-1 text-foreground">
                {driverStatus[result] ?? t('Windows 未能添加驱动，请检查驱动包。', 'Windows could not add the driver. Check the package.')}
              </p>}
            </>}>
          {tdHost && display === 'unavailable' && !connected && result !== 'restart' && result !== 'staged'
            ? <Button type="button" size="sm" variant="outline" disabled={busy || result === 'pending'} onClick={() => void stage()}>
              {t('添加驱动', 'Add driver')}
            </Button>
            : status(display ? displayState[display] : unknown)}
        </SettingRow>}
      {(pads != null || capabilities.includes('gamepad')) &&
        <SettingRow className={row} leading={<Gamepad2 size={16} />} label={t('虚拟手柄', 'Virtual gamepad')}
          description={pads === true
            ? t('连接并授权后，可在 Windows 的 joy.cpl 中检查按键。', 'Once connected and authorized, check buttons in Windows using joy.cpl.')
            : pads === false && <>
              {t('未检测到可用的虚拟手柄驱动。', 'No compatible virtual gamepad driver found.')}
              {tdHost && <DriverHelp zh={zh} driver="ViGEmBus">
                {t('ViGEmBus 已停止维护。若已安装且可用，无需重复安装。', 'ViGEmBus is archived. Keep an existing working driver.')}
              </DriverHelp>}
            </>}>
          {status(pads == null ? unknown : pads ? ready : t('不可用', 'Unavailable'))}
        </SettingRow>}
      {hasMic && <SettingRow className={row} leading={<Mic size={16} />} label={t('虚拟麦克风输出', 'Virtual microphone output')}
        description={<>
          {microphone?.error && <p role="alert" className="break-words">{microphone.error}</p>}
          {missing && <p role="status">{t('已选设备不可用，转发已暂停。', 'Forwarding paused. The selected device is unavailable.')}</p>}
          {microphone && !outputs.length && !microphone.error && <>
            {t('未检测到虚拟音频线。', 'No virtual audio cable found.')}
            {tdHost && <DriverHelp zh={zh} driver="VB-CABLE">
              {t('安装 VB-CABLE 或 Virtual Audio Cable 后，在这里选择播放端，语音应用选择配对的录音端。', 'Use VB-CABLE or Virtual Audio Cable. Select its playback endpoint here and the paired recording endpoint in your voice app.')}
            </DriverHelp>}
          </>}
          {!!outputs.length && <p>{tdHost
            ? t('使用 VB-CABLE 时，这里选 CABLE Input，语音应用选 CABLE Output。', 'For VB-CABLE, choose CABLE Input here and CABLE Output in your voice app.')
            : t('对方需在每次连接后打开麦克风。', 'The viewer must enable the microphone for each session.')}</p>}
          {connected && <p>{t('断开后可更换设备。', 'Disconnect to change devices.')}</p>}
        </>}>
        {outputs.length || missing ? <SunshineSelect label={t('虚拟麦克风输出', 'Virtual microphone output')}
          disabled={busy || connected} className="max-w-[min(100%,16rem)]" value={endpoint}
          description={endpoint || undefined}
          options={[['', t('关闭', 'Off')],
            ...(missing ? [[endpoint, t('输出不可用', 'Output unavailable')] as const] : []),
            ...outputs.map(name => [name, name] as const)]}
          onChange={onMicrophone} /> : status(microphone ? t('不可用', 'Unavailable') : unknown)}
      </SettingRow>}
    </SettingCard>
  </SettingsSection>;
}
