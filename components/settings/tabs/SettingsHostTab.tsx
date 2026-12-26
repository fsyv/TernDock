import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { settingsAnchorDomId } from '../../../domain/settingsSearchCatalog';
import { AppWindow, ChevronDown, MonitorUp, RefreshCw, ShieldCheck } from 'lucide-react';
import { useI18n } from '../../../application/i18n/I18nProvider';
import { useNativeHost } from '../../../application/state/useNativeHost';
import { hostNetworks, LOOPBACK } from '../../../domain/hostNetwork';
import { isValidPort } from '../../../domain/protocols/builtins';
import { trustedProfile, viewOnly, type HostDevice, type NetworkCategory, type HostGrant } from '../../../domain/nativeHost';
import { PowerCountdown } from '../../host/DesktopPower';
import { manifestExtra, removesAccess, restrictGrant } from '../../../domain/nativeGrants';
import { Button } from '../../ui/button';
import { ConfirmDialog } from '../../ui/confirm-dialog';
import { Input } from '../../ui/input';
import { SettingCard, SettingHint, SettingRow, SettingsSection, SettingsTabContent, Toggle } from '../settings-ui';
import { describeGrant, NativeDesktopAccess, SavedAccess } from '../../host/NativeDesktopAccess';
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '../../ui/dialog';
import { HostApprovalDialog } from './HostApprovalDialog';
import { HostAllowedApplications } from './HostAllowedApplications';
import { HostSharingHistory } from './HostSharingHistory';
import { scrollSettingsAnchorIntoView } from '../settingsFocus';
import { NativeTransfers } from '../../host/NativeTransfers';
import { HostPasswordSettings } from './HostPasswordSettings';
import { HostDeviceSetup } from './HostDeviceSetup';

export type HostSettingsInfo = Pick<import('../../../domain/nativeHost').HostSnapshot, 'standby' | 'standbyOwned'>
  & { id: string; digest?: string | null; sharingLabel?: string; canStartSharing?: boolean };

type Confirmation = { type: 'standby'; enabled: boolean } | { type: 'revoke'; device: HostDevice };

export default function SettingsHostTab({ plugin, value, onHostStatus, onIncoming, onReviewTransfers, autoLaunch, setAutoLaunch, closeToTray, setCloseToTray, appLockEnabled }: {
  plugin: NetcattyInstalledPlugin; value: string; autoLaunch?: boolean;
  appLockEnabled?: boolean;
  closeToTray?: boolean;
  onHostStatus?: (info?: HostSettingsInfo) => void;
  onReviewTransfers?: (value: string) => void;
  onIncoming?: (value: string, pending: boolean) => void;
  setAutoLaunch?: (value: boolean) => void;
  setCloseToTray?: (value: boolean) => void;
}) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const t = (cn: string, en: string) => zh ? cn : en;
  const name = plugin.manifest?.name || plugin.id;
  const { snapshot, approval, sharing, paused, pending, reading, error, peerCancelled, timedOut, send, refresh,
    discovery, applications, savingSteamGames, transfers, micOutput, transfer, power } = useNativeHost(plugin.id);
  const standbyState = snapshot?.standby;
  const standbyOwned = snapshot?.standbyOwned;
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
  const [editing, setEditing] = useState<{ peerId: string; grant: HostGrant; revision?: number; access?: HostDevice["access"]; requireConfirmation?: boolean }>();
  const group = useId();
  // null means the previous selection disappeared or changed identity.
  const [binding, setBinding] = useState<{ ip: string; name?: string; category?: NetworkCategory } | null>();
  const [advanced, setAdvanced] = useState(false);
  const [port, setPort] = useState<string>();
  const [restore, setRestore] = useState(false);
  const [confirm, setConfirm] = useState<Confirmation>();
  const automatic = plugin.id === 'terndock.host';
  const localTest = automatic && import.meta.env?.VITE_TD_QA_LOOPBACK === '1';
  const { addresses, initial } = hostNetworks(snapshot, localTest);
  const names = snapshot?.interfaceNames;
  const categories = snapshot?.networkCategories;
  const categoryName = (category?: NetworkCategory) => category === 'private' ? t('专用网络', 'Private network')
    : category === 'domain' ? t('域网络', 'Domain network')
    : category === 'public' ? t('公用网络', 'Public network') : t('网络类型未知', 'Unidentified network');
  const selected = automatic || binding === undefined ? initial
    : binding && addresses.includes(binding.ip) && binding.name === names?.[binding.ip]
      && binding.category === categories?.[binding.ip] ? binding.ip : '';
  const selectedName = names?.[selected];
  const selectedCategory = categories?.[selected];
  useEffect(() => {
    if (automatic) return;
    if (binding === undefined && selected && snapshot && !snapshot.listening) {
      setBinding({ ip: selected, name: selectedName, category: selectedCategory });
    } else if (binding && !selected && snapshot) {
      setBinding(null);
      setRestore(false);
    }
  }, [automatic, binding, selected, selectedName, selectedCategory, snapshot]);
  const selectedPort = port ?? String(snapshot?.port ?? plugin.manifest?.main.native?.defaultPort ?? '');
  const validPort = isValidPort(Number(selectedPort));
  const connected = !!sharing || !!snapshot?.connected;
  const policy = plugin.id === 'terndock.host' ? snapshot?.accessPolicy : undefined;
  const awaitingPeer = !connected && pending === 'approve';
  const resuming = !connected && snapshot?.restorePending === true;
  const listening = connected || !!snapshot?.listening || resuming;
  const busy = !!pending || !!approval;
  const canStop = !busy || reading || awaitingPeer || !!savingSteamGames;
  const standby = snapshot?.standby;
  const retryNetwork = automatic && !localTest && !!snapshot && !listening && !busy && !selected && !error && !timedOut;
  useEffect(() => {
    if (!retryNetwork) return;
    const timer = window.setTimeout(() => {
      if (document.visibilityState !== 'hidden') void send({ type: 'status' });
    }, 5000);
    const check = () => { if (document.visibilityState === 'visible') void send({ type: 'status' }); };
    document.addEventListener('visibilitychange', check);
    return () => { window.clearTimeout(timer); document.removeEventListener('visibilitychange', check); };
  }, [retryNetwork, send, snapshot]);
  // A request arriving while the confirmation is visible must not leave a
  // destructive action waiting underneath the approval dialog.
  const standbyUnavailable = confirm?.type === 'standby' && (connected || !standby ||
    (confirm.enabled ? !snapshot?.standbyUpdate && !['notInstalled', 'stopped'].includes(standby) : standby === 'notInstalled'));
  useEffect(() => {
    if (approval || standbyUnavailable) setConfirm(undefined);
  }, [approval, standbyUnavailable]);
  const currentAddress = listening ? snapshot?.address : selected;
  const loopback = currentAddress === LOOPBACK;
  const category = currentAddress && !loopback ? categories?.[currentAddress] : undefined;
  const showOptions = advanced || !selected || !validPort;
  const requiresApproval = !!currentAddress && !trustedProfile(category);
  const ownService = !automatic || standbyOwned === true;
  const canRestore = !loopback && standby === 'available' && ownService && trustedProfile(category)
    && !!plugin.manifest?.main.native?.capabilities.includes('standby');
  useEffect(() => {
    if (!canRestore || listening) setRestore(false);
  }, [canRestore, listening]);
  const automaticTargets = automatic && !localTest ? snapshot?.automaticAddresses : undefined;
  const endpoints = snapshot?.listeningAddresses?.length ? snapshot.listeningAddresses
    : snapshot?.address ? [snapshot.address] : [];
  const startSharing = (atLogin = false) => void send({ type: 'listen', address: selected, port: Number(selectedPort),
    restore: canRestore && (automatic ? atLogin : restore),
    ...(automatic && canRestore && atLogin && { startAtLogin: true as const }),
    ...(automaticTargets && { automaticAddresses: automaticTargets }) });
  const accessHint = policy?.configured
    ? t('输入访问密码即可连接，无需再次确认。', 'Connect with the access password. No further approval is needed.')
    : !requiresApproval && snapshot?.devices?.some(device => device.access === 'unattended')
    ? t('已允许无人值守的设备可直接连接，其他设备需你确认。', 'Unattended devices can connect directly. Other requests need your approval.')
    : t('每次连接都需要你确认。', 'You approve each connection.');
  const restoreTitle = automatic
    ? t('登录 Windows 后自动共享', 'Share automatically at Windows sign-in')
    : t('随 TernDock 恢复待命', 'Resume sharing when TernDock starts');
  const hostLogin = automatic && snapshot?.restore && snapshot.startAtLogin === true;
  const canConnectAlone = policy?.configured || snapshot?.devices?.some(device => device.access === 'unattended');
  const standbyLabels = {
    notInstalled: t('未启用', 'Off'),
    stopped: t('服务已停止', 'Service stopped'),
    starting: t('服务正在启动', 'Starting'),
    waitingForLogin: t('等待 Windows 解锁', 'Service running. Waiting for an unlocked local or RDP session'),
    available: ownService ? t('服务已运行', 'Service running') : t('无法确认服务归属，请检查安装版本。', 'Could not verify this installation owns the service.'),
  };
  const resumeHint = {
    login: t('请在本机或通过 RDP 登录并解锁 Windows。', 'Sign in and unlock Windows locally or over RDP.'),
    service: standby === 'stopped'
      ? t('待命服务尚未运行。服务启动后会自动重试。', 'The service is stopped. Sharing will retry when it starts.')
      : t('等待待命服务启动…', 'Waiting for the standby service…'),
    network: t('等待原来的网络恢复。更换网络前请先取消恢复。', 'Waiting for the original network. Cancel resumption to switch networks.'),
    port: t('共享端口被占用，正在重试。', 'Sharing port in use. Retrying…'),
    retry: t('暂时无法共享，正在重试。', 'Sharing unavailable. Retrying…'),
    checking: t('正在检查网络和桌面…', 'Checking the network and desktop…'),
  }[snapshot?.restoreReason ?? (standby === 'waitingForLogin' ? 'login' : 'checking')];
  const status = connected ? (paused ? t('已暂停共享', 'Sharing paused') : t('共享中', 'Sharing in progress'))
    : awaitingPeer && policy ? t('正在建立连接…', 'Starting connection…')
    : awaitingPeer ? t('等待对方确认…', 'Waiting for the other device…')
    : resuming ? t('正在恢复共享', 'Waiting to resume standby')
    : listening ? t('已开启共享，等待连接', 'Sharing enabled. Waiting for connection')
    : pending === 'listen' ? t('正在开启共享…', 'Starting sharing…') : t('未共享', 'Not sharing');
  const warning = timedOut ? t('被控端未响应，请刷新。', 'Host did not respond. Refresh to check its status.') : error;
  // The plugin process also runs while idle. Only a Host event confirms sharing.
  const sharingLabel = warning ? t('共享状态待确认', 'Check sharing status')
    : !snapshot && !sharing ? t('正在检查共享状态…', 'Checking sharing status…')
    : loopback && listening && !resuming ? status + t(' · 仅本机', ' · This PC only') : status;
  const canStartSharing = !!snapshot && !warning && !listening && !busy && !!selected && validPort;
  useEffect(() => {
    if (!onHostStatus || !automatic) return;
    onHostStatus({ id: plugin.id, digest: plugin.archiveSha256, standby: standbyState ?? null,
      standbyOwned, sharingLabel, canStartSharing });
    return () => onHostStatus();
  }, [automatic, plugin.id, plugin.archiveSha256, onHostStatus, standbyState, standbyOwned, sharingLabel, canStartSharing]);
  const devices = snapshot?.devices ?? [];
  const deviceLabel = (label: string) => label === LOOPBACK ? t('本机', 'This PC') : label;
  const connectedName = sharing && (loopback ? t('本机', 'This PC')
    : devices.find(d => d.peer_id === sharing.peerId)?.label || sharing.address);
  const editingDevice = devices.find(d => d.peer_id === editing?.peerId);
  const canRestrict = (device: HostDevice) => !connected || device.peer_id === sharing?.peerId;
  const caps = plugin.manifest?.main.native?.capabilities ?? [];
  const hasApps = snapshot && caps.includes('applications');
  const jumpToApps = () => {
    const section = document.getElementById(settingsAnchorDomId(value + '-applications'));
    if (!section) return;
    scrollSettingsAnchorIntoView(section);
    section.querySelector<HTMLElement>('input[type=search], [data-add-app]')?.focus({ preventScroll: true });
  };
  const maximum: HostGrant = {
    input: caps.includes('input'), sound: caps.includes('audio'), assistant: caps.includes('assistant') && caps.includes('input'),
    gamepad: caps.includes('gamepad') && caps.includes('input'), extra: manifestExtra(caps),
  };
  const editAccess = !!policy && !connected && editing?.revision === policy.revision;
  const selection = editing && editingDevice && restrictGrant(editAccess ? maximum : editingDevice.permissions, editing.grant);
  const changed = editingDevice && selection && (removesAccess(editingDevice.permissions, selection)
    || (editAccess && (removesAccess(selection, editingDevice.permissions) || editingDevice.access !== editing.access)));
  const requireConfirmation = editingDevice?.access === 'unattended' && !!editing?.requireConfirmation;
  const revoke = confirm?.type === 'revoke' ? confirm.device : undefined;

  return <>
    <SettingsTabContent value={value}>
      <SettingsSection anchorId={value + "-root"} title={name} leading={<MonitorUp size={16} className="text-primary" />}
        actions={<div className="flex flex-wrap gap-1">
          {hasApps && <Button variant="outline" size="sm" onClick={jumpToApps}>
            <AppWindow size={14} />{t('管理应用', 'Manage apps')}
          </Button>}
          {(!localTest || !snapshot || !!warning) && <Button variant="ghost" size="sm" disabled={busy} onClick={refresh}>
            <RefreshCw size={14} className={pending === 'status' ? 'animate-spin' : ''} />
            {t('刷新状态', 'Refresh')}
          </Button>}
        </div>}>
        {power && sharing && !paused && <PowerCountdown key={power.requestId} event={power}
          cancel={() => send({ type: 'power', action: 'cancel', requestId: power.requestId })} />}
        {warning && <p role="alert" className="break-words text-sm text-destructive">{warning}</p>}
        {!warning && snapshot?.restoreFailed && <p role="status" className="text-sm text-amber-800 dark:text-amber-300">
          {standby === 'stopped' || standby === 'notInstalled'
            ? t('自动共享已停止。请先启用待命服务，再开启自动共享。', 'Automatic sharing stopped. Enable the standby service, then start automatic sharing again.')
            : t('未能恢复共享。请检查网络和待命服务，再开启自动共享。', 'Sharing did not resume. Check the network and standby service, then start automatic sharing again.')}
        </p>}
        {!warning && peerCancelled && <p role="status" className="text-sm text-muted-foreground">
          {t('对方已取消本次连接。', 'The other device cancelled the request.')}
        </p>}
        {pending && pending !== 'listen' && !awaitingPeer && <p role="status" className="text-sm text-muted-foreground">
          {t('正在更新状态…', 'Updating status…')}</p>}
        {(snapshot || sharing) && <SettingCard divided>
          {!automatic && requiresApproval && !loopback && <p role="status" className="py-2 text-xs text-amber-700 dark:text-amber-400">
            {category === 'public'
              ? t('当前为公用网络，防火墙可能阻止连接。仅在可信网络中共享。', 'Windows marks this network as public. The firewall may block connections. Keep it on and share only on a trusted LAN.')
              : t('网络类型未知，请确认当前网络可信。', 'The network type is unknown. Check that this adapter is on a trusted LAN.')}
          </p>}
          <SettingRow className="flex-wrap [&>div:first-child]:basis-48" label={<span role="status" className="flex items-center gap-2">
              <span className={`h-2 w-2 rounded-full ${connected || resuming ? 'bg-amber-500' : listening ? 'bg-emerald-500' : 'bg-muted-foreground'}`} />
              {status}
            </span>}
            description={resuming
              ? resumeHint
              : automatic ? (
                loopback ? t('仅本机可用。其他电脑无法连接。', 'This PC only. Other computers cannot connect.') + (policy?.configured ? accessHint : '')
                : !listening && !selected && !!snapshot?.addresses.length
                ? t('暂时无法确认当前网络是否适合共享。请连接到可信的家庭或工作网络。', 'Unable to identify a suitable network. Connect to a trusted home or work network.')
                : !listening && !selected ? t('请连接 Wi-Fi 或插入网线。连接后会自动检查。', 'Connect to Wi-Fi or plug in a network cable. We’ll check again automatically.')
                : accessHint
              ) : listening
              ? snapshot?.address && <span className="flex flex-wrap items-center gap-x-2">
                  <span className="select-text font-mono text-sm text-foreground" dir="ltr">{snapshot.address}:{snapshot.port}</span>
                  {names?.[snapshot.address] && <bdi className="break-all">{names[snapshot.address]}</bdi>}
                  {loopback ? t('仅本机', 'This PC only') : categories && <span>{categoryName(category)}</span>}
                </span>
              : addresses.length === 0
                ? t('未找到局域网地址。请连接可信局域网并刷新状态。', 'No LAN address found. Connect to a trusted LAN and refresh.')
                : !selected ? (binding === null ? t('网络已变化，请重新选择。', 'Network changed. Choose a network again.')
                  : t('请选择要共享的网络。', 'Choose a network to share on.'))
                : <span className="flex flex-wrap items-center gap-x-2">
                  <span>{loopback ? t('仅本机', 'This PC only') : selectedName || t('局域网', 'Local network')}</span>
                  <span dir="ltr" className="select-text font-mono">{selected}:{selectedPort}</span>
                  {requiresApproval && !loopback && <span>{policy?.configured
                    ? t('每次连接需输入访问密码。', 'Each connection requires the password.')
                    : t('请逐次核对连接请求。', 'Each connection needs your approval.')}</span>}
                </span>}>
            {listening ? <div className="flex flex-wrap gap-2">
              {awaitingPeer && <Button size="sm" variant="outline" onClick={() => void send({ type: 'disconnect' })}>
                {t('取消本次连接', 'Cancel request')}
              </Button>}
              <Button size="sm" variant="destructive" disabled={!canStop} onClick={() => void send({ type: 'stopSharing' })}>
                {resuming ? t('取消恢复', 'Cancel resumption') : t('停止共享', 'Stop sharing')}
              </Button>
            </div> : <div className="flex items-center gap-2">
            {!automatic && !!addresses.length && selected && validPort && <Button type="button" variant="ghost" size="sm" className="my-1 text-muted-foreground"
              aria-expanded={showOptions} aria-controls={group} disabled={busy}
              onClick={() => setAdvanced(open => !open)}>
              <ChevronDown size={14} className={showOptions ? 'rotate-180' : ''} />
              {t('高级设置', 'Advanced settings')}
            </Button>}
            <Button size="sm" disabled={busy || !selected || !validPort}
              onClick={() => startSharing()}>
              {automatic && canRestore ? t('仅本次共享', 'Share this time')
                : !automatic && requiresApproval && !loopback && !policy?.configured ? t('开启共享（每次确认）', 'Start sharing (ask every time)') : t('开启共享', 'Start sharing')}
            </Button></div>}
          </SettingRow>
          {automatic && listening && !resuming && !loopback && endpoints.length > 0 &&
            <details className="py-2 text-sm text-muted-foreground">
              <summary className="w-fit cursor-pointer">{t('手动连接信息', 'Manual connection details')}</summary>
              <p className="mt-2 text-xs">{t('找不到这台电脑时，可在另一台电脑上手动输入以下地址和端口。', 'If this PC is missing from nearby computers, enter an address and port manually.')}</p>
              {endpoints.map(ip => <div key={ip} className="mt-1 flex flex-wrap items-center gap-3">
                <span className="select-text font-mono text-foreground" dir="ltr">{ip}:{snapshot?.port}</span>
                <bdi>{names?.[ip]}</bdi>
              </div>)}
            </details>}
          {!automatic && !listening && addresses.length > 0 && <fieldset id={group} disabled={busy} hidden={!showOptions} className="min-w-0 space-y-2 py-3">
            <legend className="text-sm font-medium">{t('共享网络', 'Sharing network')}</legend>
            <div className="grid max-h-48 gap-1 overflow-y-auto">
              {addresses.map(ip => <label key={ip}
                className="flex min-w-0 cursor-pointer items-center gap-2 rounded-md border border-transparent px-2 py-1.5 has-[:checked]:border-primary has-[:checked]:bg-primary/5 has-[:disabled]:cursor-default has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-inset has-[:focus-visible]:ring-ring">
                <input type="radio" className="size-4 shrink-0 accent-primary" name={group} value={ip}
                  checked={selected === ip} onChange={() => {
                    setAdvanced(true);
                    setBinding({ ip, name: names?.[ip], category: categories?.[ip] });
                    setRestore(false);
                  }} />
                <span className="flex min-w-0 flex-1 flex-wrap items-center gap-x-3 text-xs">
                  <span className="font-mono text-sm" dir="ltr">{ip}</span>
                  {names?.[ip] && <bdi className="min-w-0 flex-1 truncate text-muted-foreground" title={names[ip]}>{names[ip]}</bdi>}
                  {ip === LOOPBACK ? <span>{t('仅本机', 'This PC only')}</span> : categories && <span className={`block text-xs ${categories[ip] === 'public' ? 'text-amber-700 dark:text-amber-400' : 'text-muted-foreground'}`}>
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
          {connected && <SettingRow className="flex-wrap" label={connectedName || t('当前连接', 'Connected device')}
            description={sharing && describeGrant(sharing.permissions, zh)}>
            <div className="flex flex-wrap gap-2">
              <Button size="sm" variant="outline" disabled={busy && (!reading || !!paused)} onClick={() => void send({ type: 'pause', paused: !paused })}>
                {paused ? t('继续共享', 'Resume') : t('暂停共享', 'Pause')}
              </Button>
              <Button size="sm" variant="outline" disabled={!canStop} onClick={() => void send({ type: 'disconnect' })}>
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
          {policy ? t('正在准备连接。', 'Preparing the connection.') : t('对方确认后才能看到画面。取消本次连接后，仍可接收新请求。', 'The other device must confirm before it can see the screen. Cancel this request to keep listening for new requests.')}
        </SettingHint>}
        {automatic && listening && !resuming && !connected && !pending && !approval && <SettingHint>
          {loopback ? t('从主机库打开本机连接即可试用。', 'Open the local connection in Hosts to try it.')
            : discovery ? t('在另一台电脑上打开「新建主机 → TD Remote → 查找附近的电脑」。', 'On the other computer, open New Host → TD Remote → Find nearby computers.')
            : t('在另一台电脑上选择「新建主机 → TD Remote」，使用上方的手动连接信息。', 'Choose New Host → TD Remote on the other computer and use the manual connection details above.')}
        </SettingHint>}
        {!automatic && listening && !resuming && !connected && !pending && !approval && <SettingHint>
          {loopback ? t('仅本机可连接。请从主机库打开远程应用。', 'Only this PC can connect. Choose the local test host in Hosts.') : t('在控制端新建主机，选择对应协议并填写上面的地址和端口。', 'On the other computer, add a host with this protocol, address and port.')}
          <span className="mt-1 block">{policy?.configured
            ? t('在控制端输入访问密码即可连接。', 'Enter the access password on the viewer to connect.')
            : <>
              {(!requiresApproval && devices.some(device => device.access === 'unattended'))
                ? t('可信设备可以直接连接。', 'Only devices with unattended access can connect without confirmation.')
                : t('每次连接都需要你允许。', 'Each connection needs your approval.')}
              {t('设置关闭或最小化时，新请求会单独弹窗。', ' New requests open a separate confirmation window when Settings is closed or minimized.')}
            </>}</span>
          {!loopback && <span className="mt-1 block">{t('等待连接只表示本机已开始监听。如果没有收到请求，请查看本机 Windows 防火墙提示，并核对两端的地址、UDP 端口和允许的网络。',
            'Waiting for connection means this computer is listening. If no request arrives, check for Windows Firewall prompts here, then verify the address, UDP port and allowed networks.')}</span>}
        </SettingHint>}
        {snapshot && !loopback && (!automatic || (snapshot.listening && trustedProfile(category))) && plugin.manifest?.main.native?.capabilities.includes('discovery') && (
          <SettingRow label={automatic ? t('让附近的电脑找到我', 'Visible to nearby computers') : t('允许局域网发现', 'Allow LAN discovery')} className="flex-wrap"
            description={automatic ? (discovery && snapshot.discoveryId
              ? t('显示为 ', 'Shown as ') + (snapshot.deviceName || 'TernDock') + ' · ' + snapshot.discoveryId.slice(-6)
              : t('向附近的电脑显示设备名称，连接仍需验证。', 'Show this PC’s name on your network. Connections still require verification.') + (snapshot.deviceName ? ' ' + snapshot.deviceName : ''))
              : t('仅在可信专用网络上共享时可开启。附近设备可以看到地址和端口，连接仍需授权。',
              'Only while sharing on a trusted private network. Nearby computers can see the address and port. Access still requires approval.')}>
            <Toggle checked={!!discovery} ariaLabel={automatic ? t('让附近的电脑找到我', 'Visible to nearby computers') : t('允许局域网发现', 'Allow LAN discovery')}
              disabled={busy || (!discovery && (!snapshot.listening || !trustedProfile(category)))}
              onChange={enabled => void send({ type: 'discovery', enabled })} />
          </SettingRow>
        )}
      </SettingsSection>
      {hasApps &&
        <HostAllowedApplications anchorId={value + "-applications"} applications={applications} savingSteamGames={savingSteamGames}
          busy={busy} connected={connected} send={send} />}
      {policy && <HostPasswordSettings key={policy.revision} policy={policy} maximum={maximum} send={send}
        disabled={busy || connected || resuming} />}
      {snapshot && <HostDeviceSetup anchorId={value + '-drivers'} zh={zh} snapshot={snapshot}
        tdHost={plugin.id === 'terndock.host'} capabilities={plugin.manifest?.main.native?.capabilities ?? []}
        microphone={micOutput} busy={busy} connected={connected} refresh={refresh}
        onMicrophone={endpoint => void send({ type: 'micOutput', endpoint })} />}
      {snapshot && (!localTest || (standby && standby !== 'notInstalled')) && plugin.manifest?.main.native?.capabilities.includes('standby') && <SettingsSection anchorId={value + "-standby"} title={t('无人值守', 'Unattended access')}>
        {automatic && <SettingHint>{t('重启后，登录 Windows 才能恢复共享。TD Host 无法显示 Windows 登录界面。',
          'Sharing resumes only after Windows sign-in. TD Host cannot show the Windows sign-in screen.')}</SettingHint>}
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
          {!automatic && setCloseToTray && <SettingRow label={t('关闭主窗口后驻留托盘', 'Keep running in the tray')}
            description={t('关闭窗口时继续等待连接。完全退出后将停止共享。', 'Keep waiting after the window closes. Quitting stops sharing.')}>
            <Toggle checked={!!closeToTray} ariaLabel={t('关闭主窗口后驻留托盘', 'Keep running in the tray')} onChange={setCloseToTray} />
          </SettingRow>}
          {!automatic && setAutoLaunch && <SettingRow label={t('登录 Windows 后启动 TernDock', 'Launch TernDock at Windows sign-in')}>
            <Toggle checked={!!autoLaunch} ariaLabel={t('登录 Windows 后启动 TernDock', 'Launch TernDock at Windows sign-in')} onChange={setAutoLaunch} />
          </SettingRow>}
          <SettingRow label={restoreTitle} description={automatic && !ownService && standby === 'available'
            ? t('请先确认待命服务属于当前版本的 TD Host。', 'Verify the standby service belongs to this TD Host installation.')
            : standby === 'waitingForLogin'
            ? t('请通过本机或 RDP 登录并解锁 Windows。服务不会代你登录或解锁。', 'Sign in and unlock Windows locally or via RDP. The service cannot sign in or unlock Windows for you.')
            : loopback ? t('仅本机连接无需开机待命。', 'Local testing does not use standby.')
            : requiresApproval && !snapshot.restore
            ? automatic ? t('当前连接需要每次验证，暂时无法自动待命。', 'Sharing cannot resume automatically on this connection.')
            : t('自动待命需要专用网络或域网络。当前网络需逐次验证。', 'This network requires verification for each connection. Unattended access requires a trusted private or domain network and an unlocked local or RDP session.')
            : automatic && listening
            ? hostLogin ? t('停止共享会同时取消自动启动。', 'Stop sharing to turn off automatic startup.')
              : snapshot.restore ? t('当前需打开 TernDock 才能恢复。请检查 Windows 启动应用，再停止并重新开启共享。', 'Open TernDock to resume. Check Windows Startup apps, then stop and restart sharing.')
              : t('本次为手动共享。请先停止共享，再开启此选项。', 'Stop sharing before turning this on.')
            : listening
            ? t('停止共享将取消下次恢复。如需更改，请停止后重新开启。', 'Stop sharing to cancel automatic resumption or change this setting.')
            : automatic && canRestore
            ? t('立即共享并添加 TD Host 启动项。下次登录此账户时，仅在原网络恢复共享。', 'Share now and add TD Host to Windows Startup apps. Resume on this network when you sign in to this account.')
            : canRestore ? t('下次启动时，只在原来的可信网络上恢复共享。', 'Resume sharing only on the original trusted network.')
            : standby === 'available' ? t('连接到可信的家庭或工作网络后可用。', 'Available on trusted home and work networks.')
            : t('请先启用服务，并通过本机或 RDP 登录和解锁 Windows。', 'Enable the service, then sign in and unlock Windows locally or via RDP.')}>
            {listening
              ? <span className="text-sm">{(automatic ? hostLogin : snapshot.restore) ? t('已开启', 'On') : t('已关闭', 'Off')}</span>
              : automatic ? <Button size="sm" disabled={!canRestore || !canStartSharing}
                  onClick={() => startSharing(true)}>{t('开启自动共享', 'Start automatic sharing')}</Button>
              : <Toggle checked={restore && canRestore} onChange={setRestore}
                  disabled={!canRestore || busy} ariaLabel={restoreTitle} />}
          </SettingRow>
        </SettingCard>
        {connected && <SettingHint>{t('请先断开当前连接再更改服务。', 'Disconnect before changing the service.')}</SettingHint>}
        {automatic && (canRestore || snapshot.restore) && !canConnectAlone && <p role="status" className="text-xs text-amber-800 dark:text-amber-300">
          {t('连接仍需确认。离开前请设置访问密码，或允许已配对设备无人值守。', 'Connections still need approval. Set an access password or allow unattended access for a paired device before leaving.')}
        </p>}
        {automatic && (canRestore || snapshot.restore) && appLockEnabled && <p role="status" className="text-xs text-amber-800 dark:text-amber-300">
          {t('关闭窗口触发应用锁时，共享会暂停。登录后请先解锁 TernDock。', 'App lock can pause sharing when you close the window. Unlock TernDock after sign-in to resume sharing.')}
        </p>}
        <details className="text-xs text-muted-foreground">
          <summary className="w-fit cursor-pointer">{t('重启后怎么连接？', 'How do I connect after a restart?')}</summary>
          <p className="mt-2">{t('先登录 Windows。人不在电脑旁时，可通过已配置的 Windows 远程桌面登录同一账户，保持连接，再切回 TD Remote。', 'Sign in to Windows after restarting. You can use Windows Remote Desktop to sign in to the same account. Leave that connection open and switch back to TD Remote.')}</p>
          <p className="mt-1">{t('锁屏或完全退出 TernDock 后，远程访问会停止。', 'Locking the PC or quitting TernDock stops remote access.')}</p>
        </details>
        {!automatic && (restore || snapshot.restore) && !autoLaunch && <p className="text-xs text-amber-600 dark:text-amber-400">
          {t('当前未开启登录启动。登录后需手动打开 TernDock 才能恢复。', 'Launch at login is off. Open TernDock manually after signing in to resume.')}
        </p>}
      </SettingsSection>}
      {/* The always-on-top Host notice covers the lower right of small RDP desktops.
          Keep the last actions scrollable above it even when history is collapsed. */}
      {snapshot && <SettingsSection anchorId={value + "-devices"} title={t('已配对设备', 'Paired devices')}
        className={listening && plugin.id === 'terndock.host' ? 'pb-32' : undefined}
        leading={<ShieldCheck size={16} />}>
        <SettingCard divided>
          {!devices.length && <p className="py-4 text-sm text-muted-foreground">
            {t('还没有已配对设备。仅允许一次的连接不会保存在这里。', 'No paired devices. One-time connections are never saved here.')}
          </p>}
          {devices.map(device => <SettingRow key={device.peer_id} label={<span className="break-words">{deviceLabel(device.label)}</span>}
            description={<>
              <SavedAccess grant={device.permissions} zh={zh} verification={device.access === 'unattended' && !requiresApproval
                ? t('可信设备', 'Trusted device')
                : policy?.configured ? t('每次输入密码', 'Password required') : t('每次确认', 'Ask every time')} />
              <span className="mt-1 block select-text font-mono" title={device.peer_id}>{device.peer_id.slice(0, 12)}…</span>
            </>}>
            <div className="flex flex-wrap gap-2">
            {((policy && !connected) || device.access === 'unattended' || removesAccess(device.permissions, viewOnly)) && <Button size="sm" variant="outline" disabled={busy || !canRestrict(device)}
              onClick={() => setEditing({ peerId: device.peer_id, grant: device.permissions, access: device.access, revision: policy?.revision })}>
              {policy && !connected ? t('编辑权限', 'Edit access') : t('收紧权限', 'Limit access')}
            </Button>}
            <Button size="sm" variant="outline" disabled={busy || !canRestrict(device)}
              onClick={() => setConfirm({ type: 'revoke', device })}>{t('撤销授权', 'Revoke')}</Button>
            </div>
          </SettingRow>)}
        </SettingCard>
        {!connected && devices.length > 0 && <SettingHint>
          {t('设备权限决定可用功能的上限。控制端可以在连接偏好中关闭不需要的功能。', 'Device access sets the limit. The viewer can turn features off in Connection preferences.')}
        </SettingHint>}
        {connected && devices.some(device => device.peer_id !== sharing?.peerId) && <SettingHint>
          {t('共享期间只能撤销当前设备的授权。', 'While sharing, you can revoke only the connected device.')}
        </SettingHint>}
        {snapshot.audit && <HostSharingHistory entries={snapshot.audit} />}
      </SettingsSection>}
    </SettingsTabContent>
    {editing && editingDevice && selection && !approval && canRestrict(editingDevice) && <Dialog open onOpenChange={open => { if (!open) setEditing(undefined); }}>
      <DialogContent data-host-security-surface="" className="flex max-h-[94dvh] min-h-0 flex-col gap-3 overflow-hidden p-4 sm:p-5">
        <DialogHeader className="shrink-0 pr-8">
          <DialogTitle className="break-words line-clamp-2">{editAccess ? t('编辑设备权限', 'Edit device access') : t('收紧设备权限', 'Limit access')} · <bdi>{deviceLabel(editingDevice.label)}</bdi></DialogTitle>
        </DialogHeader>
        <div className="min-h-0 space-y-4 overflow-y-auto overscroll-contain px-1 pb-1">
          {editAccess && <SettingRow label={t('信任此设备', 'Trust this device')}
            description={t('允许这台设备在可信网络中免密连接。', 'Allow this device to reconnect automatically on trusted networks.')}>
            <Toggle checked={editing.access === 'unattended'} disabled={busy} ariaLabel={t('信任此设备', 'Trust this device')}
              onChange={checked => setEditing({ ...editing, access: checked ? 'unattended' : 'confirm_each_time' })} />
          </SettingRow>}
          {connected && <p className="text-sm text-destructive">{t('保存会立即断开当前连接。', 'Saving ends the current connection immediately.')}</p>}
          {!editAccess && editingDevice.access === 'unattended' && <label className="flex items-center gap-2 rounded-lg border p-3 text-sm">
            <input type="checkbox" disabled={busy} checked={requireConfirmation}
              onChange={e => setEditing({ ...editing, requireConfirmation: e.target.checked })} />
            {t('关闭此设备的免密连接，每次重新验证', 'Require verification on every connection')}
          </label>}
          <NativeDesktopAccess known host restricting disabled={busy} allowed={editAccess ? maximum : editingDevice.permissions}
            permissions={selection} mode="once" setMode={() => {}}
            setPermissions={grant => setEditing({ ...editing, grant })} />
        </div>
        <DialogFooter className="shrink-0 flex-row flex-wrap items-center justify-end gap-2 border-t pt-3 sm:space-x-0">
          {editing.revision !== policy?.revision
            ? <span role="alert" className="mr-auto text-xs text-destructive">{t('权限已更新，请重新打开。', 'Access changed. Reopen to edit.')}</span>
            : (changed || requireConfirmation) && <span role="status" className="mr-auto text-xs text-muted-foreground">{t('尚未保存', 'Unsaved changes')}</span>}
          <Button variant="outline" onClick={() => setEditing(undefined)}>{t('取消', 'Cancel')}</Button>
          <Button disabled={busy || (!requireConfirmation && !changed) || editing.revision !== policy?.revision} onClick={() => {
            if (editAccess && policy && editing.access) {
              void send({ type: 'deviceAccess', peerId: editing.peerId, permissions: selection,
                access: editing.access, revision: policy.revision });
            } else void send({ type: 'restrict', peerId: editing.peerId, permissions: selection,
              ...(requireConfirmation && { requireConfirmation: true as const }) });
            setEditing(undefined);
          }}>{t('保存权限', 'Save permissions')}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>}
    {approval && <HostApprovalDialog key={approval.peerId + approval.code} name={name} request={approval}
      unattendedHint={loopback ? t('仅本机连接需要逐次确认。', 'Local testing requires confirmation each time.') : requiresApproval && automatic
        ? t('此连接每次都需要验证。', 'This connection always requires verification.')
        : requiresApproval ? t(`${categoryName(category)}仅支持逐次确认。请选择「仅本次」或「记住设备」。`,
          `${categoryName(category)}. Each connection requires confirmation. Choose Once or Remember device.`)
        : standby === 'waitingForLogin'
        ? t('待命服务正在等待已解锁的本机或 RDP 会话。暂时可选择「仅本次」或「记住设备」。',
          'Standby is waiting for an unlocked local or RDP session. For now, choose Once or Remember device.')
        : undefined}
      send={send} error={error} busy={!!pending} />}
    {confirm && !approval && !standbyUnavailable && <ConfirmDialog open hostSecuritySurface busy={!!pending}
      title={revoke ? t('撤销设备授权？', 'Revoke access?')
        : confirm.type === 'standby' && confirm.enabled
          ? snapshot?.standbyUpdate ? t('更新并启动待命服务？', 'Update and start the service?') : t('启用待命服务？', 'Enable standby?')
          : t('移除待命服务？', 'Remove standby service?')}
      message={revoke ? deviceLabel(revoke.label) + ' · ' + (policy?.configured
        ? t('当前连接将断开。如果对方知道访问密码，仍可重新连接。需要阻止连接时请一并更换密码。', 'This ends the current session. Change the password too if the device should no longer be able to connect.')
        : t('此设备需要重新配对，正在使用的连接将会断开。', 'This device will need to pair again. An active connection will end.'))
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
