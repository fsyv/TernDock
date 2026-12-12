import { RefreshCw, Usb } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { sunshineRequest } from '../../infrastructure/sunshine/bridge';
import { Button } from '../ui/button';
import { useSunshineText } from './useSunshineText';

type Device = {
  busId: string;
  deviceId: string;
  name: string;
  vidPid: string;
  state: 'ready' | 'busy' | 'unshared' | 'protected';
};
type Link = {
  busId: string;
  name: string;
  state: 'connecting' | 'mapped' | 'failed';
  reason: string | null;
};
type Links = { links: Link[] };
type Status = Links & { local: string; host: string; devices: Device[] };

function explain(code: string, text: ReturnType<typeof useSunshineText>) {
  switch (code) {
    case 'disabled':
      return text('在主机的 Sunshine 网页设置中打开「输入 → USB 转发」，保存并重启服务。',
        'Enable USB forwarding under Input in Sunshine on the host, save and restart the service.');
    case 'unavailable':
      return text('主机 USB 服务未就绪，请检查 usbip-win2 驱动和转发端口。',
        'Host USB service is unavailable. Check the usbip-win2 driver and forwarding port.');
    case 'missingExporter':
      return text('本机需要安装 usbipd-win，并在其中共享要映射的设备。',
        'Install usbipd-win locally and share the device you want to map.');
    case 'exporterError':
      return text('无法读取本机 USB 共享，请检查 usbipd-win 服务。', 'Check the local usbipd-win service.');
    case 'hostError':
    case 'tlsError':
      return text('主机验证失败，请检查串流连接和配对状态。', 'Host verification failed. Check the stream and pairing.');
    case 'capabilityError':
      return text('无法读取主机 USB 状态，请确认基地版 Sunshine 支持 USB 转发。',
        'Check that the host runs a Foundation Sunshine version with USB forwarding.');
    case 'unreachable':
    case 'timeout':
      return text('无法连接主机 USB 服务，请检查转发端口。', 'Cannot reach the host USB service. Check its port.');
    case 'tunnelRejected':
    case 'importFailed':
      return text('设备导入未成功，请检查主机 usbip-win2 驱动及设备占用状态。',
        'Import failed. Check usbip-win2 on the host and whether the device is busy.');
    case 'deviceChanged':
    case 'wrongDevice':
      return text('设备已更换或共享状态有变，请刷新后重新选择。', 'Device or sharing changed. Refresh and select it again.');
    case 'closed':
      return text('USB 连接已断开', 'USB connection closed');
    case 'protected':
      return text('已保护或暂不支持', 'Protected or unsupported');
    case 'busy':
      return text('已占用', 'In use');
    case 'unshared':
      return text('尚未共享', 'Not shared');
    default:
      return code;
  }
}

function DeviceList({ sessionId }: { sessionId: string }) {
  const text = useSunshineText();
  const [status, setStatus] = useState<Status>();
  const [links, setLinks] = useState<Link[]>([]);
  const [confirm, setConfirm] = useState<Device>();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  const [pollError, setPollError] = useState('');
  const version = useRef<symbol | null>(null);
  const connected = links.some(link => link.state !== 'failed');

  // Keep the last known links available for disconnect, but never offer a
  // stale bus/device pair after enumeration or a mapping request failed.
  function invalidate(cause: unknown) {
    setStatus(undefined);
    setConfirm(undefined);
    setError(cause instanceof Error ? cause.message : String(cause));
  }

  const refresh = useCallback(async () => {
    const generation = Symbol();
    version.current = generation;
    setConfirm(undefined);
    setError('');
    setPollError('');
    setPending(true);
    try {
      const result = await sunshineRequest<Status>('usbStatus', { sessionId });
      if (version.current !== generation) return;
      setStatus(result);
      setLinks(result.links);
    } catch (cause) {
      if (version.current === generation) invalidate(cause);
    } finally {
      if (version.current === generation) setPending(false);
    }
  }, [sessionId]);

  useEffect(() => {
    void refresh();
    return () => { version.current = null; };
  }, [refresh]);

  // Poll only the in-memory session state. No device enumeration, host
  // credentials or background connection attempts on each tick.
  useEffect(() => {
    if (!connected || pending) return;
    let active = true;
    let timer: ReturnType<typeof setTimeout>;
    const update = async () => {
      try {
        const result = await sunshineRequest<Links>('usbStatus', { sessionId, linksOnly: true });
        if (active) {
          setPollError('');
          setLinks(result.links);
        }
      } catch (cause) {
        if (active) {
          setConfirm(undefined);
          setPollError((cause as Error).message);
        }
      }
      if (active) timer = setTimeout(update, 1000);
    };
    timer = setTimeout(update, 750);
    return () => { active = false; clearTimeout(timer); };
  }, [connected, pending, sessionId]);

  async function change(busId: string, deviceId?: string) {
    const generation = Symbol();
    version.current = generation;
    setPending(true);
    setConfirm(undefined);
    setError('');
    try {
      const result = deviceId
        ? await sunshineRequest<Links>('usbConnect', { sessionId, busId, deviceId })
        : await sunshineRequest<Links>('usbDisconnect', { sessionId, busId });
      if (version.current !== generation) return;
      setLinks(result.links);
      if (!deviceId) await refresh();
    } catch (cause) {
      if (version.current === generation) invalidate(cause);
    } finally {
      if (version.current === generation) setPending(false);
    }
  }

  const available = status?.devices.filter(device => !links.some(link => link.busId === device.busId)) ?? [];
  const warnings = [status?.host, status?.local, error, pollError].filter((value): value is string => !!value && value !== 'ready');
  const canMap = !pending && !pollError && status?.host === 'ready' && status.local === 'ready';
  return (
    <div className="space-y-3 p-3 text-xs leading-5">
      <div className="flex items-center justify-between gap-3">
        <span className="text-muted-foreground">{text('仅本次串流有效，结束时自动断开。', 'Mappings end with this stream.')}</span>
        <Button type="button" size="sm" variant="outline" className="h-7 shrink-0 gap-1" onClick={refresh} disabled={pending}>
          <RefreshCw size={12} className={pending ? 'animate-spin' : ''} />
          {text('刷新', 'Refresh')}
        </Button>
      </div>
      {links.map(link => (
        <div key={link.busId} className="flex items-center gap-2 rounded-lg border border-border p-2" aria-live="polite">
          <Usb size={15} className="shrink-0" />
          <div className="min-w-0 flex-1">
            <div className="break-words font-medium">{link.name} · {link.busId}</div>
            <div className={link.state === 'failed' ? 'text-destructive' : 'text-muted-foreground'}>
              {link.state === 'failed' ? explain(link.reason ?? 'closed', text)
                : pollError || !status ? text('连接状态待确认', 'Connection status unknown')
                : link.state === 'mapped' ? text('USB/IP 已连接', 'USB/IP connected') : text('正在映射…', 'Connecting…')}
            </div>
          </div>
          <Button type="button" size="sm" variant="outline" className="h-7 shrink-0" disabled={pending}
            onClick={() => void change(link.busId)}>
            {link.state === 'failed' ? text('清除', 'Dismiss') : link.state === 'mapped' ? text('断开', 'Disconnect') : text('取消', 'Cancel')}
          </Button>
        </div>
      ))}
      {warnings.length > 0 && <div role="status" className="space-y-1 rounded-lg bg-muted p-2">
        {warnings.map((code, i) => <p key={i}>{explain(code, text)}</p>)}
        {error && <p>{text('请刷新设备列表后再映射。', 'Refresh the device list before mapping again.')}</p>}
      </div>}
      {!status && pending && <p role="status">{text('正在检查主机和本机设备…', 'Checking host and local devices…')}</p>}
      <details className="text-muted-foreground">
        <summary className="cursor-pointer text-foreground">{text('支持哪些设备，如何设置？', 'Supported devices and setup')}</summary>
        <div className="mt-1 space-y-1">
          <p>{text('本机需安装 usbipd-win，并提前共享所选设备。TernDock 不会自动共享设备或安装驱动。',
            'Install usbipd-win locally and share only the device you choose. TernDock never creates shares or installs drivers.')}</p>
          <p>{text('远程主机需安装 usbip-win2 和匹配的驱动，在基地版 Sunshine 中启用 USB 转发并重启服务。',
            'Install usbip-win2 and its driver on the remote host. Enable USB forwarding in Foundation Sunshine and restart its service.')}</p>
          <p>{text('可映射部分打印机、扫描仪、音频设备、摄像头、WinUSB 外设和 Xbox 手柄。是否可用取决于设备类别和 Windows 驱动。',
            'Some printers, scanners, audio devices, cameras, WinUSB peripherals and Xbox controllers are supported, depending on their USB class and Windows driver.')}</p>
          <p>{text('键鼠、通用 HID、存储、网络设备、USB 集线器、复合设备及强制绑定的设备保留在本机。',
            'Keyboards, mice, generic HID, storage, network adapters, hubs, composite and force-bound devices stay local.')}</p>
        </div>
      </details>
      {status?.local === 'ready' && available.length === 0 && !links.length &&
        <p className="text-muted-foreground">{text('本机未检测到 USB 设备。', 'No local USB devices detected.')}</p>}
      {available.some(device => device.state === 'unshared') &&
        <p className="text-muted-foreground">{text('先在本机用 usbipd-win 共享指定设备，再刷新。共享可能允许局域网内的其他电脑访问设备。',
          'Share the selected device in usbipd-win, then refresh. Sharing may allow other computers on your LAN to access it.')}</p>}
      <ul className="divide-y divide-border">
        {available.map(device => (
          <li key={device.busId} className="space-y-2 py-2">
            <div className="flex items-center gap-2">
              <div className="min-w-0 flex-1">
                <div className="break-words font-medium">{device.name}</div>
                <span className="font-mono text-[11px] text-muted-foreground">{device.busId} · {device.vidPid}</span>
              </div>
              {device.state !== 'ready'
                ? <span className="text-muted-foreground">{explain(device.state, text)}</span>
                : confirm !== device && <Button type="button" size="sm" variant="outline" className="h-7" disabled={!canMap}
                  onClick={() => setConfirm(device)}>{text('映射', 'Map')}</Button>}
            </div>
            {confirm === device && <div className="space-y-2 rounded-lg bg-muted p-2">
              <p>{text('映射期间，这台远程主机将独占此设备，本机暂时无法使用。断开后仍会保留 usbipd-win 的共享设置。',
                'This host will have exclusive use of the device. Disconnecting keeps the existing usbipd-win share.')}</p>
              <div className="flex justify-end gap-2">
                <Button type="button" size="sm" variant="ghost" className="h-7" onClick={() => setConfirm(undefined)}>{text('取消', 'Cancel')}</Button>
                <Button type="button" size="sm" className="h-7" disabled={!canMap}
                  onClick={() => void change(device.busId, device.deviceId)}>{text('确认映射', 'Confirm mapping')}</Button>
              </div>
            </div>}
          </li>
        ))}
      </ul>
      {available.some(device => device.state === 'protected') &&
        <p className="text-muted-foreground">{text('键鼠、存储、网络和无法安全识别的设备保留在本机。',
          'Keyboards, mice, storage, network and unidentified devices stay local.')}</p>}
    </div>
  );
}

export function SunshineUsb({ sessionId }: { sessionId: string }) {
  return <DeviceList key={sessionId} sessionId={sessionId} />;
}
