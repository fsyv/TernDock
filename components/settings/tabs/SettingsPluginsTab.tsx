import { PluginThirdPartyMarket } from './PluginThirdPartyMarket';
import { PackageReview } from './DesktopCapabilityReview';
import type { HostSettingsInfo } from './SettingsHostTab';
import { DesktopExtensions, browserManager, browserPackages } from './DesktopExtensions';
import { PluginGitHubInstall } from './PluginGitHubInstall';
import { usePluginUpdateCheck } from '../../../application/state/usePluginUpdateCheck';
import { usePluginManager } from '../../../application/state/usePluginManager';
import { PluginManagementDialog } from './PluginManagementDialog';
import { PluginMarketplace } from './PluginMarketplace';
import { PluginPackageManager } from './PluginPackageManager';
import { FolderOpen } from 'lucide-react';
import { PluginStatus } from './PluginStatus';
import { PluginSettingsLanding } from './PluginSettingsLanding';
import { useMemo, useRef, useState } from 'react';

import { usePluginContributions } from '../../../application/state/usePluginContributions';
import { useI18n } from '../../../application/i18n/I18nProvider';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '../../ui/tabs';
import { Button } from '../../ui/button';
import { SettingsAnchor, SettingsTabContent } from '../settings-ui';
import { PluginSettingsEntry, PluginSettingsDialog } from '../../plugins/PluginSettingsEntry';

function PluginManagementContent({ manager, updates, initialPluginId }: {
  manager: ReturnType<typeof usePluginManager>;
  updates: ReturnType<typeof usePluginUpdateCheck>;
  initialPluginId?: string | null;
}) {
  const { t, resolvedLocale } = useI18n();
  const desktopCount = manager.plugins.filter(p => !!p.manifest?.main?.native).length;
  const zh = resolvedLocale.startsWith('zh');
  const [catalogToolbar, setCatalogToolbar] = useState<HTMLDivElement | null>(null);
  const [selectedInstalled, setSelectedInstalled] = useState<string | null>(initialPluginId ?? null);
  const [pluginView, setPluginView] = useState<'installed' | 'marketplace' | 'thirdparty'>('installed');
  return (
    <div className="space-y-5">
        <Tabs value={pluginView} onValueChange={(value) => { setSelectedInstalled(null); setPluginView(value as 'installed' | 'marketplace' | 'thirdparty'); }} className="space-y-5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <TabsList className="h-auto flex-wrap justify-start bg-muted/50">
            <TabsTrigger value="installed">{t('settings.plugins.manager.installed')} <span className="ml-2 text-muted-foreground">{manager.plugins.length}</span></TabsTrigger>
            <TabsTrigger value="marketplace">{t('settings.plugins.sources.official')}</TabsTrigger>
            <TabsTrigger value="thirdparty">{t('settings.plugins.sources.thirdparty')}</TabsTrigger>
          </TabsList>
          <div className="flex items-center gap-2">
          {pluginView === 'installed' && <PluginStatus noVault={manager.credentialStorageAvailable === false} />}
          {pluginView === 'installed' && manager.plugins.length > 0 && <Button variant="outline" size="sm" disabled={updates.busy || manager.busy || Boolean(updates.updatingId) || !manager.available || !manager.statusKnown} onClick={() => void updates.check()}>{t(updates.busy ? 'settings.plugins.landing.checkingUpdates' : 'settings.plugins.landing.checkUpdates')}</Button>}
          <div ref={setCatalogToolbar} className="flex items-center gap-2" />
          <PluginGitHubInstall disabled={!manager.available || manager.busy} onInstalled={async () => { setPluginView('installed'); await manager.refresh(); }} />
          <Button variant="outline" size="sm" disabled={!manager.available || manager.busy} onClick={() => { setPluginView('installed'); void manager.importPackage(); }}><FolderOpen size={14} className="mr-2" />{t('settings.plugins.manager.import')}</Button>
          </div>
        </div>
        <TabsContent forceMount hidden={pluginView !== 'marketplace'} value="marketplace" className="m-0 space-y-6"><PluginMarketplace installed={manager.plugins} toolbarContainer={pluginView === 'marketplace' ? catalogToolbar : undefined} noVault={manager.credentialStorageAvailable === false} onToggleEnabled={(pluginId, enabled) => manager.setEnabled(pluginId, enabled)} managerBusy={manager.busy} /></TabsContent>
        <TabsContent forceMount hidden={pluginView !== 'thirdparty'} value="thirdparty" className="m-0 space-y-6"><PluginThirdPartyMarket installed={manager.plugins} toolbarContainer={pluginView === 'thirdparty' ? catalogToolbar : undefined} noVault={manager.credentialStorageAvailable === false} onToggleEnabled={(pluginId, enabled) => manager.setEnabled(pluginId, enabled)} managerBusy={manager.busy} /></TabsContent>
        <TabsContent value="installed" className="m-0 space-y-6">
        {!selectedInstalled && desktopCount > 0 && <p className="text-sm text-muted-foreground">
          {zh ? '已安装总数包含桌面扩展和普通插件。普通插件' : 'Installed includes desktop extensions and other plugins. Other plugins'} · {manager.plugins.length - desktopCount}
        </p>}
        {!selectedInstalled && <DesktopExtensions manager={manager} />}
        {(!manager.plugins.length || manager.plugins.some(p => !p.manifest?.main?.native) || manager.error) &&
          <PluginPackageManager manager={browserManager(manager)} updates={updates} initialSelectedId={selectedInstalled} onSelectionChange={(id) => { setSelectedInstalled(id); }} detailActions={selectedInstalled && <PluginSettingsEntry key={`settings:${selectedInstalled}`} pluginId={selectedInstalled} />} />}
        </TabsContent>
        </Tabs>
    </div>
  );
}


// The manifest still calls the application engine "netcatty". Keep that
// compatibility key out of the instructions shown to users.
export function pluginError(error: string | null, locale: string) {
  if (error && /Incomplete or invalid plugin archive|invalid Zip archive|Could not find EOCD/i.test(error)) {
    return locale.startsWith('zh') ? '扩展安装包不完整或已损坏，请重新下载。已安装的版本未受影响。'
      : 'The package is incomplete or damaged. Download it again. Installed versions are unchanged.';
  }
  if (error?.includes('Plugin package changed after preview')) return locale.startsWith('zh')
    ? '安装包在核对后发生了变化，请重新选择并核对。' : 'The package changed. Select and review it again.';
  const mismatch = error?.match(/^Plugin is incompatible: Host (?:Netcatty|TernDock) version (\S+) does not satisfy ([^;\n]+)$/);
  if (!mismatch) return error;
  const [, version, required] = mismatch;
  if (locale.startsWith('zh')) {
    return version === '0.0.0'
      ? `此插件需要 TernDock ${required}。当前构建未设置版本号，请使用带版本号的安装包。`
      : `此插件需要 TernDock ${required}，当前版本为 ${version}。请使用兼容的插件或客户端版本。`;
  }
  return version === '0.0.0'
    ? `This plugin requires TernDock ${required}. This build has no version number. Use a versioned build.`
    : `This plugin requires TernDock ${required}. You have ${version}. Use a compatible plugin or client version.`;
}

export default function SettingsPluginsTab({ hostInfo, onOpenHost }: {
  hostInfo?: HostSettingsInfo; onOpenHost?: (tab: string) => void;
} = {}) {
  const { locale, resolvedLocale } = useI18n();
  const state = usePluginManager();
  const [open, setOpen] = useState(false);
  const manager = { ...state, hostInfo,
    onOpenHost: onOpenHost && ((tab: string) => { setOpen(false); onOpenHost(tab); }),
    error: pluginError(state.error, resolvedLocale) };
  const browserPlugins = useMemo(() => manager.nativeDesktopOnly ? [] : browserPackages(manager.plugins), [manager.nativeDesktopOnly, manager.plugins]);
  const updates = usePluginUpdateCheck(browserPlugins, () => manager.refresh());
  const [initialDetailId, setInitialDetailId] = useState<string | null>(null);
  const [settingsPluginId, setSettingsPluginId] = useState<string | null>(null);
  const opener = useRef<HTMLElement | null>(null);
  const managerButton = useRef<HTMLButtonElement | null>(null);
  const contributions = usePluginContributions({ locale, context: { 'netcatty.surface': 'settings' } });
  const settingsAvailable = useMemo(() => new Set(contributions.snapshot.plugins
    .filter((plugin) => plugin.settings.some((setting) => setting.visible))
    .map((plugin) => plugin.id)), [contributions.snapshot]);
  if (!manager.statusKnown || manager.nativeDesktopOnly) {
    return <SettingsTabContent value="plugins">
      <SettingsAnchor anchorId="plugins-root" className="space-y-6">
        <DesktopExtensions manager={manager} landing />
        <PackageReview manager={manager} zh={resolvedLocale.startsWith('zh')} />
        {manager.error && <p role="alert" className="text-sm text-destructive">{manager.error}</p>}
      </SettingsAnchor>
    </SettingsTabContent>;
  }
  return (
    <SettingsTabContent value="plugins">
      <SettingsAnchor anchorId="plugins-root" className="space-y-6">
        <DesktopExtensions manager={manager} landing />
        <PluginSettingsLanding manager={browserManager(manager)} hasDesktop={browserPlugins.length !== manager.plugins.length} updates={updates} managerButtonRef={managerButton} settingsAvailable={settingsAvailable} settingsError={contributions.error?.message} onManage={(pluginId, element) => {
          opener.current = element;
          if (pluginId) setSettingsPluginId(pluginId);
          else { setInitialDetailId(null); setOpen(true); }
        }} onOpenDetail={(pluginId, element) => {
          opener.current = element;
          setInitialDetailId(pluginId);
          setOpen(true);
        }} />
        <PluginManagementDialog open={open} onOpenChange={(next) => { setOpen(next); if (!next) setInitialDetailId(null); }} trigger={null} restoreFocusTo={opener} fallbackFocusTo={managerButton}>
          <PluginManagementContent key={initialDetailId ?? 'all'} manager={manager} updates={updates} initialPluginId={initialDetailId} />
        </PluginManagementDialog>
        <PackageReview manager={manager} zh={resolvedLocale.startsWith('zh')} />
        {settingsPluginId && <PluginSettingsDialog key={settingsPluginId} pluginId={settingsPluginId} onClose={() => setSettingsPluginId(null)} restoreFocusTo={opener} />}
      </SettingsAnchor>
    </SettingsTabContent>
  );
}
