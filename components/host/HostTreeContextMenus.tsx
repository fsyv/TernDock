import { AppWindow, Copy, FileSymlink, Files, Folder, FolderOpen, Globe2, Monitor, Pencil, Plus, Server, Settings2, Shield, Star, Sun, Terminal } from 'lucide-react';
import React from 'react';
import { showApps } from '../../infrastructure/sunshine/applications';
import { hasSunshine, sunshineConnection } from '../../domain/sunshine';
import { isSunshineAvailable } from '../../infrastructure/sunshine/availability';
import { useSunshineText } from '../sunshine/useSunshineText';
import { useNativeDesktops, nativeLan } from '../../application/state/nativeDesktops';
import { browseApplications, useQuickLaunch } from '../../application/state/nativeQuickLaunch';
import { desktopPluginId, desktopPort, isLanAddress, withNativeDesktop } from '../../domain/nativeDesktop';
import { readWake, wakeAdapterChanged, wakeEndpoint } from '../../application/state/nativeWake';
import { toast } from '../ui/toast';
import {
  RdpProtocolIcon,
  SystemRdpClientIcon,
  SystemVncClientIcon,
  VncProtocolIcon,
} from '../icons/RemoteDesktopIcons';

import { useI18n } from '../../application/i18n/I18nProvider';
import { requestOpenDualPaneSftp } from '../../application/state/sftp/sftpDualPaneOpenStore';
import { useSettingsChromeStore } from '../../application/state/settingsChromeStore';
import { sanitizeHost } from '../../domain/host';
import { isPluginHostProtocol } from '../../domain/pluginConnection';
import {
  buildHostForProtocolOverride,
  getAvailableRemoteDesktopProtocols,
  getHostEnabledProtocols,
  hasCompanionRdp,
  hasCompanionVnc,
  resolveHostDefaultConnectProtocol,
  shouldPromptHostProtocolOnConnect,
  type RemoteDesktopProtocol,
} from '../../domain/remoteDesktop';
import { canOpenDualPaneSftp } from '../../domain/sftpDualPaneOpen';
import type { Host } from '../../types';
import { ContextMenuContent, ContextMenuItem, ContextMenuShortcut, ContextMenuSub, ContextMenuSubContent, ContextMenuSubTrigger } from '../ui/context-menu';
import { collectOwnedPluginMenus, comparePluginMenus, usePluginContributions } from '../../application/state/usePluginContributions';
import { PluginContributionIcon } from '../plugins/PluginContributionIcon';

export interface HostTreeHostContextMenuHandlers {
  onConnect: (host: Host) => void;
  onConnectRemoteDesktop?: (host: Host, protocol: RemoteDesktopProtocol) => void;
  onOpenSystemRemoteDesktop?: (host: Host, protocol: RemoteDesktopProtocol) => void;
  onOpenBrowser?: (host: Host) => void;
  onEditHost?: (host: Host) => void;
  onRenameHost?: (host: Host) => void;
  onDuplicateHost: (host: Host) => void;
  onCopyHostname?: (host: Host) => void;
  onCopyCredentials: (host: Host) => void;
  onDeleteHost: (host: Host) => void;
}

export const OpenDualPaneSftpMenuItem: React.FC<{ host: Host }> = ({ host }) => {
  const { t } = useI18n();
  const { showSftpTab } = useSettingsChromeStore();
  if (!showSftpTab || !canOpenDualPaneSftp(host)) return null;
  return (
    <ContextMenuItem onClick={() => requestOpenDualPaneSftp(host.id)}>
      <Files className="mr-2 h-4 w-4" /> {t('vault.hosts.openSftp')}
    </ContextMenuItem>
  );
};

function NativeAppMenu({ host, plugin, name, defaultPort }: { host: Host; plugin: string; name: string; defaultPort?: number }) {
  const text = useSunshineText();
  const quick = useQuickLaunch(host, plugin, defaultPort);
  const canBrowse = defaultPort && plugin === 'terndock.remote';
  if (!quick && !canBrowse) return null;
  return <ContextMenuSub>
    <ContextMenuSubTrigger>
      <AppWindow size={15} className="mr-2" />
      <bdi className="max-w-48 truncate">{name}</bdi> · {text('远程应用', 'Remote apps')}
    </ContextMenuSubTrigger>
    <ContextMenuSubContent className="max-h-80 max-w-[min(20rem,85vw)] overflow-y-auto">
      {canBrowse && <ContextMenuItem onClick={() => void browseApplications(host, plugin, defaultPort!)
        .catch(() => toast.error(text('暂时无法连接，请重试。', 'Could not connect. Try again.')))}>
        <AppWindow className="mr-2 size-4" />{text('浏览应用和窗口…', 'Browse apps and windows…')}
      </ContextMenuItem>}
      {quick?.offline && <p className="px-2 py-1 text-xs text-muted-foreground">
        {text('连接并核对设备和应用后打开', 'Connect, verify the device and app, then open')}
      </p>}
      {quick?.apps.map(app => <ContextMenuItem key={app.id}
        onClick={() => void quick.launch(app).catch(() =>
          toast.error(text('应用或授权已变化，请重新打开菜单。', 'The app or its permissions changed. Reopen the menu.')))}>
        {quick.favorites.includes(app.id) ? <Star className="mr-2 size-4 shrink-0 fill-current text-amber-500" /> :
          <AppWindow className="mr-2 size-4 shrink-0" />}
        <bdi className="min-w-0 truncate" title={app.title}>{app.title}</bdi>
      </ContextMenuItem>)}
    </ContextMenuSubContent>
  </ContextMenuSub>;
}

export const CompanionRemoteDesktopMenuItems: React.FC<{
  host: Host;
  onConnect?: (host: Host) => void;
  onConnectRemoteDesktop?: (host: Host, protocol: RemoteDesktopProtocol) => void;
}> = ({ host, onConnect, onConnectRemoteDesktop }) => {
  const { t } = useI18n();
  const text = useSunshineText();
  const enabled = getHostEnabledProtocols(host);
  const desktops = useNativeDesktops();
  const nativeAvailable = onConnect && !isPluginHostProtocol(host.protocol) && isLanAddress(host.hostname) && desktops.length > 0;
  const wakes = desktops.flatMap(p => {
    const entry = p.manifest?.main.native;
    if (!entry || entry.api !== 2 || entry.platform !== 'windows-x86_64' || !entry.capabilities?.includes('wake')) return [];
    const port = desktopPluginId(host) === p.id ? desktopPort(host) : nativeAvailable ? entry.defaultPort : 0;
    const target = wakeEndpoint(host, p.id, port);
    return target && readWake(target) ? [{ target, name: p.manifest?.name || p.id }] : [];
  });
  const showSunshine = Boolean(onConnect) && hasSunshine(host);
  const showRdp = Boolean(onConnectRemoteDesktop) && (hasCompanionRdp(host) || (showSunshine && host.protocol === 'rdp'));
  const showVnc = Boolean(onConnectRemoteDesktop) && (hasCompanionVnc(host) || (showSunshine && host.protocol === 'vnc'));
  const defaultProto = resolveHostDefaultConnectProtocol(host);
  const promptsOnConnect = shouldPromptHostProtocolOnConnect(host);
  const showDirectSsh =
    Boolean(onConnect) &&
    (showRdp || showVnc || showSunshine) && enabled.includes('ssh') &&
    (promptsOnConnect || defaultProto !== 'ssh');
  const launchers = desktops.filter(p => p.manifest?.main.native?.capabilities?.includes('applications')
    && (!desktopPluginId(host) || p.id === desktopPluginId(host)));
  if (!launchers.length && !wakes.length && !nativeAvailable && !showRdp && !showVnc && !showSunshine && !showDirectSsh) return null;
  return (
    <>
      {launchers.map(p => <NativeAppMenu key={p.id} host={host} plugin={p.id} name={p.manifest!.name}
        defaultPort={onConnect && isLanAddress(host.hostname) && p.manifest!.main.native!.api === 2
          ? p.manifest!.main.native!.defaultPort : undefined} />)}
      {wakes.map(({ target, name }) => <ContextMenuItem key={'wake:' + target.plugin}
        onClick={() => void nativeLan.wake(target.plugin, target.address, readWake(target), !target.manual)
        .then(() => toast.success(text('唤醒请求已发送', 'Wake request sent')))
        .catch(error => toast.error(wakeAdapterChanged(error)
          ? text('此地址的网卡已变更。请核对主机地址并重新连接。', 'The adapter at this address changed. Check the address and reconnect.')
          : text('唤醒失败，请检查专用网络和网卡地址。', 'Check the private network and MAC address.')))}>
        <Monitor size={15} className="mr-2" />{text('唤醒电脑', 'Wake computer')}
        {wakes.length > 1 && <bdi className="ml-2 truncate text-muted-foreground">{name}</bdi>}
      </ContextMenuItem>)}
      {nativeAvailable && desktops.map(p => <ContextMenuItem key={'open:' + p.id} onClick={() =>
        onConnect(withNativeDesktop(host, p.id, p.manifest!.main.native!.defaultPort))}>
        <Monitor size={15} className="mr-2 text-primary" />{text('连接', 'Connect to')} {p.manifest!.name}
      </ContextMenuItem>)}
      {showSunshine && isSunshineAvailable() && onConnect && (promptsOnConnect || defaultProto !== 'sunshine') && (
        <ContextMenuItem onClick={() => onConnect(sunshineConnection(host))}>
          <Sun size={15} className="mr-2 text-amber-500" /> {text("连接 Sunshine 桌面", "Connect to Sunshine desktop")}
        </ContextMenuItem>
      )}
      {showSunshine && isSunshineAvailable() && (
        <ContextMenuItem onClick={() => showApps(host)}>
          <AppWindow size={15} className="mr-2" /> {text("远程应用", "Remote apps")}
        </ContextMenuItem>
      )}
      {showSunshine && onConnect && enabled.includes('telnet') && (promptsOnConnect || defaultProto !== 'telnet') && (
        <ContextMenuItem onClick={() => {
          const dispatch = buildHostForProtocolOverride(host, 'telnet', host.telnetPort ?? (host.protocol === 'telnet' ? host.port : undefined) ?? 23);
          onConnect({ ...dispatch.host, connectProtocolBehavior: 'default' });
        }}>
          <Terminal size={15} className="mr-2" /> {text("连接 Telnet", "Connect via Telnet")}
        </ContextMenuItem>
      )}
      {showDirectSsh && onConnect && (
        <ContextMenuItem
          onClick={() => {
            const dispatch = buildHostForProtocolOverride(host, 'ssh', host.port || 22);
            onConnect({ ...dispatch.host, connectProtocolBehavior: 'default' });
          }}
        >
          <Shield className="mr-2 h-4 w-4 text-sky-500" /> {t('vault.hosts.connectSsh')}
        </ContextMenuItem>
      )}
      {showRdp && onConnectRemoteDesktop && (promptsOnConnect || defaultProto !== 'rdp') && (
        <ContextMenuItem onClick={() => onConnectRemoteDesktop(host, 'rdp')}>
          <RdpProtocolIcon size={15} className="mr-2 text-blue-500" /> {t('vault.hosts.connectRdp')}
        </ContextMenuItem>
      )}
      {showVnc && onConnectRemoteDesktop && (promptsOnConnect || defaultProto !== 'vnc') && (
        <ContextMenuItem onClick={() => onConnectRemoteDesktop(host, 'vnc')}>
          <VncProtocolIcon size={15} className="mr-2 text-teal-500" /> {t('vault.hosts.connectVnc')}
        </ContextMenuItem>
      )}
    </>
  );
};

export const OpenSystemRemoteDesktopMenuItems: React.FC<{
  host: Host;
  onOpenSystemRemoteDesktop?: (host: Host, protocol: RemoteDesktopProtocol) => void;
}> = ({ host, onOpenSystemRemoteDesktop }) => {
  const { t } = useI18n();
  if (!onOpenSystemRemoteDesktop) return null;
  const protocols = getAvailableRemoteDesktopProtocols(host);
  if (protocols.length === 0) return null;
  return (
    <>
      {protocols.includes('rdp') && (
        <ContextMenuItem onClick={() => onOpenSystemRemoteDesktop(host, 'rdp')}>
          <SystemRdpClientIcon size={15} className="mr-2 text-blue-500/85" /> {t('vault.hosts.openInSystemRdp')}
        </ContextMenuItem>
      )}
      {protocols.includes('vnc') && (
        <ContextMenuItem onClick={() => onOpenSystemRemoteDesktop(host, 'vnc')}>
          <SystemVncClientIcon size={15} className="mr-2 text-teal-500/85" /> {t('vault.hosts.openInSystemVnc')}
        </ContextMenuItem>
      )}
    </>
  );
};

export const OpenHostBrowserMenuItem: React.FC<{ host: Host; onOpenBrowser?: (host: Host) => void }> = ({ host, onOpenBrowser }) => {
  const { t } = useI18n();
  if (!onOpenBrowser || (host.protocol && !['ssh', 'mosh', 'local'].includes(host.protocol))) return null;
  return <ContextMenuItem onClick={() => onOpenBrowser(host)}><Globe2 className="mr-2 h-4 w-4" /> {t('terminal.browser.open')}</ContextMenuItem>;
};

export const HostTreeHostContextMenuContent: React.FC<
  HostTreeHostContextMenuHandlers & { host: Host; enterConnects?: boolean }
> = ({
  host,
  enterConnects,
  onConnect,
  onConnectRemoteDesktop,
  onOpenSystemRemoteDesktop,
  onOpenBrowser,
  onEditHost,
  onRenameHost,
  onDuplicateHost,
  onCopyHostname,
  onCopyCredentials,
  onDeleteHost,
}) => {
  const { t } = useI18n();
  const safeHost = sanitizeHost(host);
  const pluginContributions = usePluginContributions({
    context: {
      'netcatty.surface': 'host/context',
      'host.id': safeHost.id,
      'host.protocol': safeHost.protocol ?? 'ssh',
    },
  });
  const pluginMenus = collectOwnedPluginMenus(pluginContributions.snapshot.plugins)
    .filter((menu) => menu.location === 'host/context' && menu.visible)
    .sort(comparePluginMenus);
  const canCopyHostname = Boolean(onCopyHostname) && !isPluginHostProtocol(safeHost.protocol);

  return (
    <ContextMenuContent>
      <ContextMenuItem shortcut={enterConnects ? 'Enter' : undefined} onClick={() => onConnect(safeHost)}>
        <Monitor className="mr-2 h-4 w-4" /> {t('vault.hosts.connect')}
      </ContextMenuItem>
      <OpenDualPaneSftpMenuItem host={safeHost} />
      <CompanionRemoteDesktopMenuItems
        host={safeHost}
        onConnect={onConnect}
        onConnectRemoteDesktop={onConnectRemoteDesktop}
      />
      <OpenHostBrowserMenuItem host={safeHost} onOpenBrowser={onOpenBrowser} />
      <OpenSystemRemoteDesktopMenuItems
        host={safeHost}
        onOpenSystemRemoteDesktop={onOpenSystemRemoteDesktop}
      />
      {onEditHost && (
        <ContextMenuItem onClick={() => onEditHost(host)}>
          <Settings2 className="mr-2 h-4 w-4" /> {t('terminal.layer.hostTree.editHost')}
        </ContextMenuItem>
      )}
      {onRenameHost && (
        <ContextMenuItem onClick={() => onRenameHost(host)}>
          <Pencil className="mr-2 h-4 w-4" /> {t('common.rename')}
        </ContextMenuItem>
      )}
      <ContextMenuItem onClick={() => onDuplicateHost(host)}>
        <Copy className="mr-2 h-4 w-4" /> {t('action.duplicate')}
      </ContextMenuItem>
      {canCopyHostname ? (
        <ContextMenuItem onClick={() => onCopyHostname?.(host)}>
          <Copy className="mr-2 h-4 w-4" /> {t('terminal.statusbar.copyHostname.label')}
        </ContextMenuItem>
      ) : null}
      {host.protocol !== 'sunshine' && !desktopPluginId(host) && <ContextMenuItem onClick={() => onCopyCredentials(host)}>
        <Server className="mr-2 h-4 w-4" /> {t('vault.hosts.copyCredentials')}
      </ContextMenuItem>}
      <ContextMenuItem
        onClick={() => onDeleteHost(host)}
        className="text-destructive focus:text-destructive"
      >
        <Server className="mr-2 h-4 w-4" /> {t('action.delete')}
      </ContextMenuItem>
      {pluginMenus.map((menu) => (
        <ContextMenuItem
          key={menu.id}
          disabled={!menu.enabled}
          onClick={(event) => void pluginContributions.executeCommand(event.altKey && menu.alt ? menu.alt : menu.command, { hostId: safeHost.id }, {
            'netcatty.surface': 'host/context',
            'host.id': safeHost.id,
            'host.protocol': safeHost.protocol ?? 'ssh',
          }).catch(() => {})}
        >
          <PluginContributionIcon pluginId={menu.pluginId} icon={menu.icon} className="mr-2" />
          {menu.title}
          {menu.checked && <span className="ml-auto pl-4" aria-hidden="true">✓</span>}
          {menu.shortcut && <ContextMenuShortcut>{menu.shortcut}</ContextMenuShortcut>}
        </ContextMenuItem>
      ))}
    </ContextMenuContent>
  );
};

export interface HostTreeGroupContextMenuHandlers {
  onNewHost?: (groupPath: string) => void;
  onNewGroup: (parentPath?: string) => void;
  onRenameGroup: (groupPath: string) => void;
  onDeleteGroup: (groupPath: string) => void;
  onUnmanageGroup?: (groupPath: string) => void;
}

export const HostTreeGroupContextMenuContent: React.FC<
  HostTreeGroupContextMenuHandlers & { groupPath: string; isManaged: boolean }
> = ({
  groupPath,
  isManaged,
  onNewHost,
  onNewGroup,
  onRenameGroup,
  onDeleteGroup,
  onUnmanageGroup,
}) => {
  const { t } = useI18n();

  return (
    <ContextMenuContent>
      {onNewHost && (
        <ContextMenuItem onClick={() => onNewHost(groupPath)}>
          <Plus className="mr-2 h-4 w-4" /> {t('terminal.layer.hostTree.newHostInGroup')}
        </ContextMenuItem>
      )}
      <ContextMenuItem onClick={() => onNewGroup(groupPath)}>
        <Folder className="mr-2 h-4 w-4" /> {t('vault.hosts.newGroup')}
      </ContextMenuItem>
      <ContextMenuItem onClick={() => onRenameGroup(groupPath)}>
        <FolderOpen className="mr-2 h-4 w-4" /> {t('vault.groups.rename')}
      </ContextMenuItem>
      <ContextMenuItem
        onClick={() => onDeleteGroup(groupPath)}
        className="text-destructive focus:text-destructive"
      >
        <FolderOpen className="mr-2 h-4 w-4" /> {t('vault.groups.delete')}
      </ContextMenuItem>
      {isManaged && onUnmanageGroup && (
        <ContextMenuItem onClick={() => onUnmanageGroup(groupPath)}>
          <FileSymlink className="mr-2 h-4 w-4" /> {t('vault.managedSource.unmanage')}
        </ContextMenuItem>
      )}
    </ContextMenuContent>
  );
};
