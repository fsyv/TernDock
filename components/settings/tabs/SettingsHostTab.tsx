import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { MonitorUp, RefreshCw, ShieldCheck } from 'lucide-react';
import { useI18n } from '../../../application/i18n/I18nProvider';
import { useNativeHost } from '../../../application/state/useNativeHost';
import { isLanAddress } from '../../../domain/nativeDesktop';
import { isValidPort } from '../../../domain/protocols/builtins';
import { trustedProfile, type HostDevice, type NetworkCategory, type HostGrant } from '../../../domain/nativeHost';
import { restrictGrant, supportsExtendedGrants } from '../../../domain/nativeGrants';
import { Button } from '../../ui/button';
import { ConfirmDialog } from '../../ui/confirm-dialog';
import { Input } from '../../ui/input';
import { SettingCard, SettingHint, SettingRow, SettingsSection, SettingsTabContent, Toggle } from '../settings-ui';
import { describeGrant, NativeDesktopAccess } from '../../host/NativeDesktopAccess';
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '../../ui/dialog';
import { HostApprovalDialog } from './HostApprovalDialog';
import { HostAllowedApplications } from './HostAllowedApplications';
import { HostSharingHistory } from './HostSharingHistory';
import { scrollSettingsAnchorIntoView } from '../settingsFocus';
import { NativeTransfers } from '../../host/NativeTransfers';
import { SunshineSelect } from '../../sunshine/SunshineSelect';

export type StandbyInfo = Pick<import('../../../domain/nativeHost').HostSnapshot, 'standby' | 'standbyOwned'>
  & { id: string; digest?: string | null };

type Confirmation = { type: 'standby'; enabled: boolean } | { type: 'revoke'; device: HostDevice };

export default function SettingsHostTab({ plugin, value, onStandbyStatus, onIncoming, onReviewTransfers, autoLaunch, setAutoLaunch, closeToTray, setCloseToTray }: {
  plugin: NetcattyInstalledPlugin; value: string; autoLaunch?: boolean;
  closeToTray?: boolean;
  onStandbyStatus?: (info?: StandbyInfo) => void;
  onReviewTransfers?: (value: string) => void;
  onIncoming?: (value: string, pending: boolean) => void;
  setAutoLaunch?: (value: boolean) => void;
  setCloseToTray?: (value: boolean) => void;
}) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const t = (cn: string, en: string) => zh ? cn : en;
  const name = plugin.manifest?.name || plugin.id;
  const { snapshot, approval, sharing, paused, pending, error, peerCancelled, timedOut, send, refresh,
    discovery, applications, transfers, micOutput, transfer } = useNativeHost(plugin.id);
  const standbyState = snapshot?.standby;
  const standbyOwned = snapshot?.standbyOwned;
  useEffect(() => {
    if (!onStandbyStatus || plugin.id !== 'terndock.host') return;
    onStandbyStatus({ id: plugin.id, digest: plugin.archiveSha256, standby: standbyState ?? null, standbyOwned });
    return () => onStandbyStatus();
  }, [plugin.id, plugin.archiveSha256, onStandbyStatus, standbyState, standbyOwned]);
  const offer = sharing && !paused ? transfers?.find(f => f.incoming && f.state === 'offered') : undefined;
  const pendingOffer = !!offer;
  useEffect(() => {
    onIncoming?.(value, pendingOffer);
    return () => onIncoming?.(value, false);
  }, [onIncoming, pendingOffer, value]);
  const review = offer?.reviewId;
  const lastReview = useRef<string | undefined>(undefined);
  useLayoutEffect(() => {
    if (!review || lastReview.current === review) return;
    lastReview.current = review;
    onReviewTransfers?.(value);
  }, [onReviewTransfers, review, value]);
  // The tab stays subscribed even when Radix has unmounted its content.
  // Focus the actual pending row when it mounts, never a decision button.
  const focusedReview = useRef<string | undefined>(undefined);
  const focusOffer = useCallback((row: HTMLDivElement | null) => {
    if (!row || !review || focusedReview.current === review) return;
    focusedReview.current = review;
    row.focus({ preventScroll: true });
    scrollSettingsAnchorIntoView(row, 'auto');
  }, [review]);
  const [editing, setEditing] = useState<{ peerId: string; grant: HostGrant; requireConfirmation?: boolean }>();
  const group = useId();
  const [binding, setBinding] = useState<{ ip: string; name?: string; category?: NetworkCategory }>();
  const [port, setPort] = useState<string>();
  const [restore, setRestore] = useState(false);
  const [confirm, setConfirm] = useState<Confirmation>();
  const addresses = snapshot?.addresses.filter(isLanAddress) ?? [];
  const names = snapshot?.interfaceNames;
  const categories = snapshot?.networkCategories;
  const categoryName = (category?: NetworkCategory) => category === 'private' ? t('专用网络', 'Private network')
    : category === 'domain' ? t('域网络', 'Domain network')
    : category === 'public' ? t('公用网络', 'Public network') : t('网络类型未知', 'Unidentified network');
  const selected = binding && addresses.includes(binding.ip) && binding.name === names?.[binding.ip]
    && binding.category === categories?.[binding.ip] ? binding.ip : '';
  useEffect(() => {
    if (binding && !selected) {
      setBinding(undefined);
      setRestore(false);
    }
  }, [binding, selected]);
  const selectedPort = port ?? String(snapshot?.port ?? plugin.manifest?.main.native?.defaultPort ?? '');
  const validPort = isValidPort(Number(selectedPort));
  const connected = !!sharing || !!snapshot?.connected;
  const awaitingPeer = !connected && pending === 'approve';
  const resuming = !connected && snapshot?.restorePending === true;
  const listening = connected || !!snapshot?.listening || resuming;
  const busy = !!pending || !!approval;
  const standby = snapshot?.standby;
  // A request arriving while the confirmation is visible must not leave a
  // destructive action waiting underneath the approval dialog.
  const standbyUnavailable = confirm?.type === 'standby' && (connected || !standby ||
    (confirm.enabled ? !snapshot?.standbyUpdate && !['notInstalled', 'stopped'].includes(standby) : standby === 'notInstalled'));
  useEffect(() => {
    if (approval || standbyUnavailable) setConfirm(undefined);
  }, [approval, standbyUnavailable]);
  const virtualDisplay = snapshot?.virtualDisplayStatus;
  const missingMic = !!micOutput?.endpoint && !micOutput.outputs.includes(micOutput.endpoint);
  const currentAddress = listening ? snapshot?.address : selected;
  const category = currentAddress ? categories?.[currentAddress] : undefined;
  const requiresApproval = !!currentAddress && !trustedProfile(category);
  const canRestore = standby === 'available' && trustedProfile(category)
    && !!plugin.manifest?.main.native?.capabilities.includes('standby');
  useEffect(() => {
    if (!canRestore || listening) setRestore(false);
  }, [canRestore, listening]);
  const restoreTitle = t('随 TernDock 恢复待命', 'Resume sharing when TernDock starts');
  const standbyLabels = {
    notInstalled: t('未启用', 'Off'),
    stopped: t('服务已停止', 'Service stopped'),
    starting: t('服务正在启动', 'Starting'),
    waitingForLogin: t('服务已启动，等待本机或 RDP 会话登录并解锁', 'Service running. Waiting for an unlocked local or RDP session'),
    available: t('服务已就绪', 'Ready'),
  };
  const status = connected ? (paused ? t('已暂停共享', 'Sharing paused') : t('正在共享桌面', 'Sharing desktop'))
    : awaitingPeer ? t('等待对方确认…', 'Waiting for the other device…')
    : resuming ? t('等待恢复待命', 'Waiting to resume standby')
    : listening ? t('共享已开启，等待连接', 'Sharing enabled. Waiting for connection')
    : pending === 'listen' ? t('正在开启共享…', 'Starting sharing…') : t('未共享', 'Not sharing');
  const warning = timedOut ? t('被控端未响应，请刷新状态。', 'Host did not respond. Refresh to check its status.') : error;
  const devices = snapshot?.devices ?? [];
  const editingDevice = devices.find(d => d.peer_id === editing?.peerId);
  const canRequireConfirmation = !!snapshot?.canRequireConfirmation;
  const canRestrict = (device: HostDevice) => !connected || (canRequireConfirmation && device.peer_id === sharing?.peerId);
  const revoke = confirm?.type === 'revoke' ? confirm.device : undefined;

  return <>
    <SettingsTabContent value={value}>
      <SettingsSection anchorId={value + "-root"} title={name} leading={<MonitorUp size={16} className="text-primary" />}
        actions={<Button variant="ghost" size="sm" disabled={busy} onClick={refresh}>
          <RefreshCw size={14} className={pending === 'status' ? 'animate-spin' : ''} />
          {t('刷新状态', 'Refresh')}
        </Button>}>
        {warning && <p role="alert" className="break-words text-sm text-destructive">{warning}</p>}
        {!warning && peerCancelled && <p role="status" className="text-sm text-muted-foreground">
          {t('对方已取消本次连接。', 'The other device cancelled the request.')}
        </p>}
        {pending && pending !== 'listen' && !awaitingPeer && <p role="status" className="text-sm text-muted-foreground">
          {t('正在更新状态…', 'Updating status…')}</p>}
        {(snapshot || sharing) && <SettingCard divided>
          {!listening && addresses.length > 0 && <fieldset disabled={busy} className="min-w-0 space-y-2 py-3">
            <legend className="float-left w-full pt-3 text-sm font-medium">{t('选择本机局域网地址', 'Choose a local LAN address')}</legend>
            <p className="clear-both pt-1 text-xs text-muted-foreground">
              {t('选择与控制端在同一局域网的网卡，只在此地址接收连接。', 'Choose the adapter on the same LAN as the other computer. Only this address will listen.')}
            </p>
            <div className="grid max-h-44 grid-cols-[repeat(auto-fit,minmax(min(100%,13rem),1fr))] gap-2 overflow-y-auto">
              {addresses.map(ip => <label key={ip}
                className="flex min-w-0 cursor-pointer items-center gap-3 rounded-lg border border-input px-3 py-2 has-[:checked]:border-primary has-[:checked]:bg-primary/5 has-[:disabled]:cursor-default has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-inset has-[:focus-visible]:ring-ring">
                <input type="radio" className="size-4 shrink-0 accent-primary" name={group} value={ip}
                  checked={selected === ip} onChange={() => {
                    setBinding({ ip, name: names?.[ip], category: categories?.[ip] });
                    setRestore(false);
                  }} />
                <span className="min-w-0">
                  <span className="block font-mono text-sm" dir="ltr">{ip}</span>
                  {names?.[ip] && <bdi className="block truncate text-xs text-muted-foreground" title={names[ip]}>{names[ip]}</bdi>}
                  {categories && <span className={`block text-xs ${categories[ip] === 'public' ? 'text-amber-700 dark:text-amber-400' : 'text-muted-foreground'}`}>
                    {categoryName(categories[ip])}
                  </span>}
                </span>
              </label>)}
            </div>
            <label className="flex flex-wrap items-center gap-2 text-sm">
              {t('端口', 'Port')}
              <Input type="number" min={1} max={65535} aria-label={t('端口', 'Port')} aria-invalid={!validPort}
                className="w-24" value={selectedPort} onChange={event => setPort(event.target.value)} />
              {!validPort && <span role="alert" className="text-xs text-destructive">{t('请输入 1 至 65535 的整数', 'Enter a number from 1 to 65535')}</span>}
            </label>
          </fieldset>}
          {requiresApproval && <p role="status" className="py-2 text-xs text-amber-700 dark:text-amber-400">
            {category === 'public'
              ? t('Windows 将此网络标为公用，防火墙可能阻止连接。请保持防火墙开启，仅在可信局域网内共享。', 'Windows marks this network as public. The firewall may block connections. Keep it on and share only on a trusted LAN.')
              : t('无法识别网络类型，请先确认此网卡连接到可信局域网。', 'The network type is unknown. Check that this adapter is on a trusted LAN.')}
          </p>}
          <SettingRow className="flex-wrap [&>div:first-child]:basis-48" label={<span role="status" className="flex items-center gap-2">
              <span className={`h-2 w-2 rounded-full ${connected ? 'bg-amber-500' : listening ? 'bg-emerald-500' : 'bg-muted-foreground'}`} />
              {status}
            </span>}
            description={resuming
              ? standby === 'available'
                ? t('尚未监听。正在等待原专用网络或域网络与端口就绪。如需更换网络，请先取消恢复。', 'No active listener. Waiting for the original trusted network and port. Cancel resumption to change networks.')
                : t('尚未监听。通过本机或 RDP 登录并解锁 Windows、原网卡就绪后会恢复待命。', 'No active listener. Standby resumes once a local or RDP session is unlocked and the original network adapter is ready.')
              : listening
              ? snapshot?.address && <span className="flex flex-wrap items-center gap-x-2">
                  <span className="select-text font-mono text-sm text-foreground" dir="ltr">{snapshot.address}:{snapshot.port}</span>
                  {names?.[snapshot.address] && <bdi className="break-all">{names[snapshot.address]}</bdi>}
                  {categories && <span>{categoryName(category)}</span>}
                </span>
              : addresses.length === 0
                ? t('未找到局域网地址。请连接可信局域网并刷新状态。', 'No LAN address found. Connect to a trusted LAN and refresh.')
                : requiresApproval
                ? t('开启后，请逐次核对连接请求。更换网络后，点击「刷新状态」。', 'Review each incoming connection. After changing networks, click Refresh status.')
                : t('如 Windows 防火墙询问，请仅允许受信任的专用网络。请勿在公用网络上共享或将端口开放到公网。',
                  'If Windows Firewall asks, allow only trusted private networks. Do not share on public networks or expose this port to the internet.')}>
            {listening ? <div className="flex flex-wrap gap-2">
              {awaitingPeer && <Button size="sm" variant="outline" onClick={() => void send({ type: 'disconnect' })}>
                {t('取消本次连接', 'Cancel request')}
              </Button>}
              <Button size="sm" variant="destructive" disabled={busy && !awaitingPeer} onClick={() => void send({ type: 'stopSharing' })}>
                {resuming ? t('取消恢复', 'Cancel resumption') : t('停止共享', 'Stop sharing')}
              </Button>
            </div> : <Button size="sm" disabled={busy || !selected || !validPort}
              onClick={() => void send({ type: 'listen', address: selected, port: Number(selectedPort), restore: canRestore && restore })}>
              {requiresApproval ? t('开启共享（每次确认）', 'Start sharing (ask every time)') : t('开启共享', 'Start sharing')}
            </Button>}
          </SettingRow>
          {connected && <SettingRow className="flex-wrap" label={sharing?.address || t('当前连接', 'Connected device')}
            description={sharing && describeGrant(sharing.permissions, zh)}>
            <div className="flex flex-wrap gap-2">
              <Button size="sm" variant="outline" disabled={busy} onClick={() => void send({ type: 'pause', paused: !paused })}>
                {paused ? t('继续共享', 'Resume') : t('暂停共享', 'Pause')}
              </Button>
              <Button size="sm" variant="outline" disabled={busy} onClick={() => void send({ type: 'disconnect' })}>
                {t('断开此连接', 'Disconnect')}
              </Button>
            </div>
          </SettingRow>}
        </SettingCard>}
        {sharing && !paused && <NativeTransfers key={sharing.peerId || sharing.address} host disabled={busy}
          grant={sharing.permissions} transfers={transfers} onRequest={transfer} reviewRef={focusOffer} />}
        {connected && paused && <SettingHint>
          {t('对方现在看不到新画面，也不能操作。暂停期间若连接中断，将停止共享并取消自动恢复。',
            'New frames and control are paused. Disconnecting while paused stops sharing and cancels automatic resumption.')}
        </SettingHint>}
        {awaitingPeer && <SettingHint>
          {t('对方确认后才能看到画面。取消本次连接后，仍可接收新请求。', 'The other device must confirm before it can see the screen. Cancel this request to keep listening for new requests.')}
        </SettingHint>}
        {listening && !resuming && !connected && !pending && !approval && <SettingHint>
          {t('在另一台电脑的「新建主机」中选择对应协议，填写上面的地址和端口。设置关闭或最小化时，新请求会弹出独立确认窗口。',
            'In New Host on the other computer, choose the matching protocol and enter the address and port above. New requests open a separate confirmation window when Settings is closed or minimized.')}
          <span className="mt-1 block">{canRestore && devices.some(device => device.access === 'unattended')
            ? t('仅已获无人值守授权的设备可免确认连接。', 'Only devices with unattended access can connect without confirmation.')
            : t('每次连接都需要核对验证码并确认权限。关闭确认窗口将拒绝本次请求。', 'Each connection needs your approval. Closing the confirmation declines the request.')}</span>
          <span className="mt-1 block">{t('等待连接只表示本机已开始监听。如果没有收到请求，请查看本机 Windows 防火墙提示，并核对两端的地址、UDP 端口和允许的网络。',
            'Waiting for connection means this computer is listening. If no request arrives, check for Windows Firewall prompts here, then verify the address, UDP port and allowed networks.')}</span>
        </SettingHint>}
        {snapshot && plugin.manifest?.main.native?.capabilities.includes('discovery') && (
          <SettingRow label={t('允许局域网发现', 'Allow LAN discovery')} className="flex-wrap"
            description={t('仅在可信专用网络上共享时可开启。附近设备可以看到地址和端口，连接仍需授权。',
              'Only while sharing on a trusted private network. Nearby computers can see the address and port. Access still requires approval.')}>
            <Toggle checked={!!discovery} ariaLabel={t('允许局域网发现', 'Allow LAN discovery')}
              disabled={busy || (!discovery && (!snapshot.listening || !trustedProfile(category)))}
              onChange={enabled => void send({ type: 'discovery', enabled })} />
          </SettingRow>
        )}
        {snapshot && plugin.manifest?.main.native?.capabilities.includes('microphone') && micOutput && (
          <SettingRow label={t('虚拟麦克风输出', 'Virtual microphone output')} className="flex-wrap"
            description={micOutput.error || (missingMic
              ? t('此前选择的虚拟音频线已不可用，麦克风转发已暂停。请重新选择输出。', 'The selected virtual audio cable is unavailable. Microphone forwarding is paused. Choose another output.')
              : micOutput.outputs.length
              ? t('仅选择已安装的虚拟音频线。对方仍需在每次连接中主动打开麦克风。',
                'Select an installed virtual audio cable. The viewer must enable the microphone each session.')
              : t('没有找到可用的虚拟音频线。', 'No virtual audio cable found.'))}>
            <SunshineSelect label={t('虚拟麦克风输出', 'Virtual microphone output')}
              disabled={busy || connected} className="max-w-full" value={micOutput.endpoint}
              options={[['', t('关闭', 'Off')],
                ...(missingMic ? [[micOutput.endpoint, t('输出不可用', 'Output unavailable')] as const] : []),
                ...Array.from(new Set(micOutput.outputs)).map(name => [name, name] as const)]}
              onChange={endpoint => void send({ type: 'micOutput', endpoint })} />
          </SettingRow>
        )}
        {snapshot?.gamepadAvailable === false && <SettingHint>
          {t('本机暂不支持手柄转发。请检查虚拟手柄驱动。键鼠控制不受影响。',
            'Gamepad forwarding is unavailable on this computer. Check the virtual gamepad driver. Keyboard and mouse control are unaffected.')}
        </SettingHint>}
        {virtualDisplay && virtualDisplay !== 'ready' && <SettingHint>
          {virtualDisplay === 'rdp'
            ? t('当前为 RDP 会话，无法创建虚拟扩展屏。切回本机桌面后刷新状态。', 'Virtual displays cannot be created during RDP. Switch back to the local desktop and refresh.')
            : virtualDisplay === 'locked'
              ? t('解锁本机后可检查虚拟显示器状态。', 'Unlock the local desktop to check virtual displays.')
              : t('暂时无法创建虚拟扩展屏。请检查兼容的已签名虚拟显示驱动。已有显示器仍可使用。', 'Virtual display creation is unavailable. Check the compatible signed display driver. Existing displays are unaffected.')}
        </SettingHint>}
      </SettingsSection>
      {snapshot && plugin.manifest?.main.native?.capabilities.includes('standby') && <SettingsSection anchorId={value + "-standby"} title={t('无人值守', 'Unattended access')}>
        <SettingCard divided>
          <SettingRow label={t('待命服务', 'Standby service')} className="flex-wrap"
            description={standby ? standbyLabels[standby] : t('无法读取服务状态', 'Service status unavailable')}>
            <div className="flex flex-wrap gap-2">
              {standby && (snapshot.standbyUpdate || ['notInstalled', 'stopped'].includes(standby)) && <Button size="sm" variant="outline"
                disabled={busy || connected} onClick={() => setConfirm({ type: 'standby', enabled: true })}>
                {snapshot.standbyUpdate ? t('更新待命服务', 'Update service') : t('启用待命', 'Enable standby')}
              </Button>}
              {standby && standby !== 'notInstalled' && <Button size="sm" variant="outline" disabled={busy || connected}
                onClick={() => setConfirm({ type: 'standby', enabled: false })}>{t('移除服务', 'Remove service')}</Button>}
            </div>
          </SettingRow>
          {setCloseToTray && <SettingRow label={t('关闭主窗口后驻留托盘', 'Keep running in the tray')}
            description={t('关闭窗口时继续等待连接。完全退出后将停止共享。', 'Keep waiting after the window closes. Quitting stops sharing.')}>
            <Toggle checked={!!closeToTray} ariaLabel={t('关闭主窗口后驻留托盘', 'Keep running in the tray')} onChange={setCloseToTray} />
          </SettingRow>}
          {setAutoLaunch && <SettingRow label={t('登录 Windows 后启动 TernDock', 'Launch TernDock at Windows sign-in')}>
            <Toggle checked={!!autoLaunch} ariaLabel={t('登录 Windows 后启动 TernDock', 'Launch TernDock at Windows sign-in')} onChange={setAutoLaunch} />
          </SettingRow>}
          <SettingRow label={restoreTitle} description={standby === 'waitingForLogin'
            ? t('请通过本机或 RDP 登录并解锁 Windows。服务不会代你登录或解锁。', 'Sign in and unlock Windows locally or via RDP. The service cannot sign in or unlock Windows for you.')
            : requiresApproval && !snapshot.restore
            ? t('当前网络须逐次确认。无人值守需要可信的专用网络或域网络，并保持本机或 RDP 会话已登录且已解锁。', 'This network requires confirmation for each connection. Unattended access requires a trusted private or domain network and an unlocked local or RDP session.')
            : listening
            ? t('停止共享将取消下次恢复。如需更改，请停止后重新开启。', 'Stop sharing to cancel automatic resumption or change this setting.')
            : canRestore ? t('勾选后点击「开启共享」。下次启动时核对原网络、网卡、地址和端口。', 'Select this before starting sharing. The original network, adapter, address and port are checked on startup.')
            : standby === 'available' ? t('请先选择已识别的专用网络或域网络。', 'Select a recognized private or domain network first.')
            : t('请先启用服务，并通过本机或 RDP 登录和解锁 Windows。', 'Enable the service, then sign in and unlock Windows locally or via RDP.')}>
            {listening
              ? <span className="text-sm">{snapshot.restore ? t('已开启', 'On') : t('已关闭', 'Off')}</span>
              : <Toggle checked={restore && canRestore} onChange={setRestore}
                  disabled={!canRestore || busy} ariaLabel={restoreTitle} />}
          </SettingRow>
        </SettingCard>
        <SettingHint>{connected ? t('请先断开当前连接再更改服务。', 'Disconnect before changing the service.')
          : t('重启后通过本机或 RDP 登录 Windows。请开启「登录 Windows 后启动 TernDock」和「随 TernDock 恢复待命」。待命服务不会自动登录或解锁。锁定或完全退出 TernDock 时无法连接。', 'After a reboot, sign in locally or via RDP. Enable launch at sign-in and resume sharing at startup. The service does not sign in to Windows or unlock the session. Devices cannot connect while TernDock is locked or has quit.')}</SettingHint>
        {(restore || snapshot.restore) && !autoLaunch && <p className="text-xs text-amber-600 dark:text-amber-400">
          {t('当前未开启登录启动。登录后需手动打开 TernDock 才能恢复。', 'Launch at login is off. Open TernDock manually after signing in to resume.')}
        </p>}
      </SettingsSection>}
      {snapshot && plugin.manifest?.main.native?.capabilities.includes('applications') &&
        <HostAllowedApplications anchorId={value + "-applications"} applications={applications} busy={busy} connected={connected} send={send} />}
      {snapshot && <SettingsSection anchorId={value + "-devices"} title={t('已配对设备', 'Paired devices')} leading={<ShieldCheck size={16} />}>
        <SettingCard divided>
          {!devices.length && <p className="py-4 text-sm text-muted-foreground">
            {t('还没有已配对设备。仅允许一次的连接不会保存在这里。', 'No paired devices. One-time connections are never saved here.')}
          </p>}
          {devices.map(device => <SettingRow key={device.peer_id} label={<span className="break-words">{device.label}</span>}
            description={<>
              <span>{device.access === 'unattended' ? t('无人值守', 'Unattended') : t('每次确认', 'Ask every time')} · {describeGrant(device.permissions, zh)}</span>
              <span className="mt-1 block select-text font-mono" title={device.peer_id}>{device.peer_id.slice(0, 12)}…</span>
            </>}>
            <div className="flex flex-wrap gap-2">
            {(canRequireConfirmation || device.permissions.extra || supportsExtendedGrants(plugin.manifest?.main.native?.capabilities)) && <Button size="sm" variant="outline" disabled={busy || !canRestrict(device)}
              onClick={() => setEditing({ peerId: device.peer_id, grant: device.permissions })}>
              {t('收紧权限', 'Limit access')}
            </Button>}
            <Button size="sm" variant="outline" disabled={busy || (connected && device.peer_id !== sharing?.peerId)}
              onClick={() => setConfirm({ type: 'revoke', device })}>{t('撤销授权', 'Revoke')}</Button>
            </div>
          </SettingRow>)}
        </SettingCard>
        {connected && devices.some(device => device.peer_id !== sharing?.peerId) && <SettingHint>
          {t('共享期间只能撤销当前设备的授权。', 'While sharing, you can revoke only the connected device.')}
        </SettingHint>}
        {snapshot.audit && <HostSharingHistory entries={snapshot.audit} />}
      </SettingsSection>}
    </SettingsTabContent>
    {editing && editingDevice && !approval && canRestrict(editingDevice) && <Dialog open onOpenChange={open => { if (!open) setEditing(undefined); }}>
      <DialogContent data-host-security-surface="" className="max-h-[90vh] overflow-y-auto">
        <DialogHeader><DialogTitle>{t('收紧设备权限', 'Limit access')} · <bdi>{editingDevice.label}</bdi></DialogTitle></DialogHeader>
        <p className="text-xs text-muted-foreground">{t('移除的权限需要重新配对才能恢复。', 'Restoring removed permissions requires pairing again.')}</p>
        {connected && <p className="text-sm text-destructive">{t('保存会立即断开当前连接。', 'Saving ends the current connection immediately.')}</p>}
        {canRequireConfirmation && editingDevice.access === 'unattended' && <label className="flex items-center gap-2 rounded-lg border p-3 text-sm">
          <input type="checkbox" disabled={busy} checked={!!editing.requireConfirmation}
            onChange={e => setEditing({ ...editing, requireConfirmation: e.target.checked })} />
          {t('关闭此设备的无人值守，每次连接都要确认', 'Require approval every time this device connects')}
        </label>}
        <NativeDesktopAccess known host restricting disabled={busy} allowed={editingDevice.permissions}
          permissions={restrictGrant(editingDevice.permissions, editing.grant)} mode="once" setMode={() => {}}
          setPermissions={grant => setEditing({ ...editing, grant })} />
        <DialogFooter>
          <Button variant="outline" onClick={() => setEditing(undefined)}>{t('取消', 'Cancel')}</Button>
          <Button disabled={busy} onClick={() => {
            void send({ type: 'restrict', peerId: editing.peerId, permissions: restrictGrant(editingDevice.permissions, editing.grant),
              ...(editing.requireConfirmation && canRequireConfirmation ? { requireConfirmation: true as const } : {}) });
            setEditing(undefined);
          }}>{t('保存权限', 'Save permissions')}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>}
    {approval && <HostApprovalDialog key={approval.peerId + approval.code} name={name} request={approval}
      unattendedHint={requiresApproval
        ? t(`${categoryName(category)}仅支持逐次确认。请选择「仅本次」或「记住设备」。`,
          `${categoryName(category)}. Each connection requires confirmation. Choose Once or Remember device.`)
        : standby === 'waitingForLogin'
        ? t('待命服务正在等待已解锁的本机或 RDP 会话。暂时可选择「仅本次」或「记住设备」。',
          'Standby is waiting for an unlocked local or RDP session. For now, choose Once or Remember device.')
        : undefined}
      send={send} error={error} busy={!!pending} />}
    {confirm && !approval && !standbyUnavailable && <ConfirmDialog open hostSecuritySurface busy={!!pending}
      title={revoke ? t('撤销设备授权？', 'Revoke access?')
        : confirm.type === 'standby' && confirm.enabled
          ? snapshot?.standbyUpdate ? t('更新并启动待命服务？', 'Update and start the service?') : t('启用开机待命？', 'Enable standby?')
          : t('移除待命服务？', 'Remove standby service?')}
      message={revoke ? revoke.label + ' · ' + t('此设备需要重新配对，正在使用的连接将会断开。', 'This device will need to pair again. An active connection will end.')
        : confirm.type === 'standby' && confirm.enabled
          ? t('需要 Windows 管理员确认。操作期间暂停监听。若已开启恢复待命，成功后会重新检查网络及登录状态再恢复。',
            'Requires Windows administrator approval. Listening pauses during setup. If automatic standby is on, the network and sign-in will be checked before resuming.')
          : t('需要 Windows 管理员确认。移除服务会停止共享并关闭自动恢复。',
            'Requires Windows administrator approval. Removing the service stops sharing and turns off automatic standby.')}
      destructive={!!revoke} confirmLabel={revoke ? t('撤销授权', 'Revoke') : t('继续', 'Continue')}
      onOpenChange={open => { if (!open) setConfirm(undefined); }}
      onConfirm={() => {
        if (confirm.type === 'revoke') void send({ type: 'revoke', peerId: confirm.device.peer_id });
        else void send(confirm);
        setConfirm(undefined);
      }} />}
  </>;
}
