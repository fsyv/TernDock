import React, { useEffect, useMemo, useState } from "react";
import { ArrowUpCircle, Bug, Check, Github, Loader2, MessageCircle, Newspaper, RefreshCcw } from "lucide-react";
import AppLogo from "./AppLogo";
import AppWordmark from "./AppWordmark";
import { Button } from "./ui/button";
import { cn } from "../lib/utils";
import { useApplicationBackend } from "../application/state/useApplicationBackend";
import type { UpdateState, UseUpdateCheckResult } from "../application/state/useUpdateCheck";
import { useI18n } from "../application/i18n/I18nProvider";
import { SettingsAnchor, SettingsTabContent } from "./settings/settings-ui";
import { toast } from "./ui/toast";
import { PROJECT_URL, RELEASES_PAGE_URL } from "../infrastructure/config/projectLinks";

type AppInfo = {
  name: string;
  version: string;
  platform?: string;
};

const BUG_REPORT_TEMPLATE = "bug_report.yml";

const mapIssuePlatform = (platform?: string) => {
  switch (platform) {
    case "darwin":
      return "macOS";
    case "win32":
      return "Windows";
    case "linux":
      return "Linux";
    default:
      return undefined;
  }
};

/** Opens GitHub's Bug Report issue form with fields prefilled from the running app. */
export const buildIssueUrl = (appInfo: AppInfo) => {
  const params = new URLSearchParams({
    template: BUG_REPORT_TEMPLATE,
    title: "[Bug] ",
  });

  if (appInfo.version) {
    params.set("version", appInfo.version);
  }

  const platform = mapIssuePlatform(appInfo.platform);
  if (platform) {
    params.set("platform", platform);
  }

  const installSource =
    appInfo.version === "0.0.0"
      ? "Built from source"
      : appInfo.platform === "darwin" ? "GitHub Release (macOS DMG)" : "GitHub Release (Windows installer)";
  params.set("install_source", installSource);

  const ua = typeof navigator !== "undefined" ? navigator.userAgent : "unknown";
  params.set(
    "logs",
    `Reported from TernDock Settings (${appInfo.name} ${appInfo.version || "unknown"}).\n\nUser-Agent: ${ua}`,
  );

  return `${PROJECT_URL}/issues/new?${params.toString()}`;
};

const ActionRow: React.FC<{
  icon: React.ReactNode;
  title: string;
  subtitle: string;
  href: string;
  onOpen: (url: string) => void;
}> = ({ icon, title, subtitle, href, onOpen }) => (
  <a
    href={href}
    onClick={(event) => {
      event.preventDefault();
      onOpen(href);
    }}
    className={cn(
      "w-full flex items-center gap-3 rounded-lg px-3 py-3 text-left",
      "hover:bg-muted/50 transition-colors"
    )}
  >
    <div className="shrink-0 text-muted-foreground">{icon}</div>
    <div className="min-w-0">
      <div className="text-sm font-medium leading-tight">{title}</div>
      <div className="text-xs text-muted-foreground mt-0.5 truncate">{subtitle}</div>
    </div>
  </a>
);

interface SettingsApplicationTabProps {
  updateState: UpdateState;
  checkNow: UseUpdateCheckResult['checkNow'];
  openReleasePage: UseUpdateCheckResult['openReleasePage'];
  installUpdate: UseUpdateCheckResult['installUpdate'];
  startDownload: UseUpdateCheckResult['startDownload'];
  isUpdateDemoMode: boolean;
}

export default function SettingsApplicationTab({ updateState, checkNow, openReleasePage, installUpdate, startDownload, isUpdateDemoMode }: SettingsApplicationTabProps) {
  const { t } = useI18n();
  const { openExternal, getApplicationInfo, manualUpdates } = useApplicationBackend();
  const [appInfo, setAppInfo] = useState<AppInfo>({ name: "TernDock", version: "" });

  useEffect(() => {
    let cancelled = false;
    const load = async () => {
      try {
        const info = await getApplicationInfo();
        if (!cancelled && info?.name && typeof info?.version === "string") {
          setAppInfo(info);
        }
      } catch {
        // Ignore: running in browser/dev without Electron bridge
      }
    };
    void load();
    return () => {
      cancelled = true;
    };
  }, [getApplicationInfo]);

  const handleOpenExternal = async (url: string) => {
    try {
      await openExternal(url);
    } catch (err) {
      console.warn("[SettingsApplicationTab] openExternal failed:", err);
      toast.error(
        t("settings.application.openExternal.failedBody"),
        t("settings.application.openExternal.failedTitle"),
      );
    }
  };

  const handleCheckForUpdates = async () => {
    // In demo mode, allow checking even for dev builds
    if (!manualUpdates && !isUpdateDemoMode && (!appInfo.version || appInfo.version === '0.0.0')) {
      // Dev build - just open releases page
      openReleasePage();
      return;
    }

    const result = await checkNow();
    // Manual installs show a persistent status and actionable link below the button.
    if (manualUpdates) return;

    if (result?.error) {
      toast.error(t('update.error'));
    } else if (result?.hasUpdate && result.latestRelease) {
      toast.info(
        t('update.available.message', { version: result.latestRelease.version }),
        t('update.available.title')
      );
    } else if (result) {
      toast.success(
        t('update.upToDate.message', { version: appInfo.version }),
        t('update.upToDate.title')
      );
    }

  };

  const issueUrl = useMemo(() => buildIssueUrl(appInfo), [appInfo]);

  return (
    <SettingsTabContent value="application">
      <div className="flex flex-col lg:flex-row gap-10 lg:gap-14">
        <div className="lg:w-[320px] shrink-0">
          <div className="flex items-center gap-4">
            <AppLogo className="w-16 h-16" />
            <div>
              <AppWordmark accessibleLabel="TernDock" className="h-8 w-auto text-foreground" />
              <div className="flex items-center gap-2 mt-1">
                <span className="text-sm text-muted-foreground">
                  {appInfo.version ? appInfo.version : " "}
                </span>
                {/* Update badge - reflects auto-download state */}
                {!manualUpdates && updateState.latestRelease && (updateState.hasUpdate || updateState.autoDownloadStatus === 'downloading' || updateState.autoDownloadStatus === 'ready') && (
                  <button
                    onClick={() => updateState.autoDownloadStatus === 'ready' ? installUpdate() : updateState.autoDownloadStatus === 'downloading' ? undefined : startDownload()}
                    className={cn(
                      "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-xs font-medium",
                      updateState.autoDownloadStatus === 'ready'
                        ? "bg-green-100 dark:bg-green-900 text-green-700 dark:text-green-300 hover:bg-green-200 dark:hover:bg-green-800"
                        : "bg-blue-100 dark:bg-blue-900 text-blue-700 dark:text-blue-300 hover:bg-blue-200 dark:hover:bg-blue-800",
                      "transition-colors cursor-pointer"
                    )}
                  >
                    <ArrowUpCircle size={12} />
                    v{updateState.latestRelease.version}{' '}
                    {updateState.autoDownloadStatus === 'ready'
                      ? t('update.restartNow')
                      : updateState.autoDownloadStatus === 'downloading'
                        ? `${updateState.downloadPercent}%`
                        : t('update.downloadNow')}
                  </button>
                )}
              </div>
            </div>
          </div>

          <SettingsAnchor anchorId="application-check-updates" className="mt-6">
            <Button
              variant="secondary"
              className="gap-2"
              onClick={() => void handleCheckForUpdates()}
              disabled={updateState.isChecking || updateState.manualCheckStatus === 'checking' || updateState.autoDownloadStatus === 'downloading' || updateState.autoDownloadStatus === 'ready'}
            >
              {updateState.isChecking ? (
                <Loader2 size={16} className="animate-spin" />
              ) : updateState.manualCheckStatus === 'up-to-date' ? (
                <Check size={16} />
              ) : (
                <RefreshCcw size={16} />
              )}
              {updateState.isChecking
                ? t("update.checking")
                : t("settings.application.checkUpdates")
              }
            </Button>
          </SettingsAnchor>
          {manualUpdates && (
            <div className="mt-3 space-y-2 text-sm" role="status">
              {updateState.manualCheckStatus === 'up-to-date' && (
                <p className="text-muted-foreground">{t('settings.update.upToDate')}</p>
              )}
              {updateState.manualCheckStatus === 'error' && (
                <p className="text-destructive">{t(`settings.update.${updateState.manualFailure ?? 'error'}`)}</p>
              )}
              {updateState.hasUpdate && updateState.latestRelease && (
                <p>{t('settings.update.available', { version: updateState.latestRelease.version })}</p>
              )}
              {(updateState.hasUpdate || updateState.manualCheckStatus === 'error') && (
                <Button variant="outline" size="sm" onClick={openReleasePage}>
                  {t(updateState.hasUpdate ? 'settings.update.manualDownload' : 'settings.update.viewReleases')}
                </Button>
              )}
            </div>
          )}
          {!manualUpdates && updateState.latestRelease && (updateState.hasUpdate || updateState.autoDownloadStatus === 'ready' || updateState.autoDownloadStatus === 'downloading') && (
            <div className="mt-3 space-y-2 text-sm">
              {updateState.latestRelease.body && (
                <p className="max-h-36 overflow-auto whitespace-pre-wrap break-words text-muted-foreground">
                  {updateState.latestRelease.body}
                </p>
              )}
              <button type="button" className="text-primary underline-offset-4 hover:underline" onClick={openReleasePage}>
                {t("settings.application.whatsNew")} · v{updateState.latestRelease.version}
              </button>
            </div>
          )}
        </div>

        <div className="flex-1">
          <div className="space-y-2">
            <SettingsAnchor anchorId="application-report-problem">
              <ActionRow
                icon={<Bug size={18} />}
                title={t("settings.application.reportProblem")}
                subtitle={t("settings.application.reportProblem.subtitle")}
                href={issueUrl}
                onOpen={handleOpenExternal}
              />
            </SettingsAnchor>
            <SettingsAnchor anchorId="application-community">
              <ActionRow
                icon={<MessageCircle size={18} />}
                title={t("settings.application.community")}
                subtitle={t("settings.application.community.subtitle")}
                href={`${PROJECT_URL}/discussions`}
                onOpen={handleOpenExternal}
              />
            </SettingsAnchor>
            <SettingsAnchor anchorId="application-github">
              <ActionRow
                icon={<Github size={18} />}
                title="GitHub"
                subtitle={t("settings.application.github.subtitle")}
                href={PROJECT_URL}
                onOpen={handleOpenExternal}
              />
            </SettingsAnchor>
            <SettingsAnchor anchorId="application-whats-new">
              <ActionRow
                icon={<Newspaper size={18} />}
                title={t("settings.application.whatsNew")}
                subtitle={t("settings.application.whatsNew.subtitle")}
                href={RELEASES_PAGE_URL}
                onOpen={handleOpenExternal}
              />
            </SettingsAnchor>
          </div>
        </div>
      </div>

    </SettingsTabContent>
  );
}
