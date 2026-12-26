import React from "react";
import { useWindowControls } from "../../application/state/useWindowControls";
import { requestPluginSettings } from "../../application/syncSettingsNavigation";
import { Monitor } from "lucide-react";
import { useNativeDesktopChoices } from "../../application/state/nativeDesktops";
import { desktopPluginId } from "../../domain/nativeDesktop";
import { hasSunshine } from "../../domain/sunshine";
import { SunshineBadge } from "./SunshineBadge";

import { useI18n } from "../../application/i18n/I18nProvider";
import type { Host } from "../../domain/models";
import {
  hasCompanionRdp,
  hasCompanionVnc,
  isRdpProtocol,
  isVncProtocol,
  type RemoteDesktopProtocol,
} from "../../domain/remoteDesktop";
import { RdpProtocolIcon, VncProtocolIcon } from "../icons/RemoteDesktopIcons";
import { guardHostActivation } from "../remoteDesktop/canvasGesture";
import { Tooltip, TooltipContent, TooltipTrigger } from "../ui/tooltip";

export interface HostRemoteDesktopIndicatorsProps {
  host: Host;
  size?: number;
  manageDisabled?: boolean;
  onConnect?: (host: Host) => void;
  onConnectRemoteDesktop?: (host: Host, protocol: RemoteDesktopProtocol) => void;
}

export function NativeDesktopBadge({ id, size, manage }: { id: string; size: number; manage?: boolean }) {
  const desktop = useNativeDesktopChoices().find(p => p.id === id);
  const { resolvedLocale } = useI18n();
  const zh = resolvedLocale?.startsWith("zh");
  const label = desktop?.enabled ? desktop.name : desktop
    ? desktop.name + (zh ? " · 已停用" : " · Disabled")
    : id + (zh ? " · 不可用" : " · Unavailable");
  if (manage && !desktop?.enabled) {
    return <DisabledExtension label={label} status={desktop ? (zh ? "已停用" : "Disabled") : (zh ? "不可用" : "Unavailable")}
      action={zh ? "插件设置" : "Plugins"} />;
  }
  return <span role="img" aria-label={label} title={label} className={desktop?.enabled ? "text-primary" : "text-muted-foreground"}>
    <Monitor size={size} />
  </span>;
}

function DisabledExtension({ label, status, action }: { label: string; status: string; action: string }) {
  const { openSettingsWindow } = useWindowControls();
  return <button type="button" title={label} aria-label={label + " · " + action}
    className="shrink-0 rounded bg-muted px-1 text-xs text-muted-foreground hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
    onDoubleClick={event => event.stopPropagation()}
    onClick={event => {
      event.stopPropagation();
      if (event.detail > 1) return;
      requestPluginSettings();
      void openSettingsWindow();
    }}>{status} · <span className="underline">{action}</span></button>;
}

export const HostRemoteDesktopIndicators: React.FC<HostRemoteDesktopIndicatorsProps> = ({
  host,
  size = 14,
  manageDisabled,
  onConnect,
  onConnectRemoteDesktop,
}) => {
  const { t } = useI18n();
  const id = desktopPluginId(host);
  if (id) return <NativeDesktopBadge id={id} size={size} manage={manageDisabled} />;
  const isStandaloneRdp = isRdpProtocol(host.protocol);
  const isStandaloneVnc = isVncProtocol(host.protocol);
  const companionRdp = !isStandaloneRdp && hasCompanionRdp(host);
  const companionVnc = !isStandaloneVnc && hasCompanionVnc(host);

  if (!isStandaloneRdp && !isStandaloneVnc && !companionRdp && !companionVnc && !hasSunshine(host)) {
    return null;
  }

  const renderIndicator = (
    key: string,
    protocol: RemoteDesktopProtocol,
    tooltipText: string,
    clickable: boolean,
  ) => {
    const isRdp = protocol === "rdp";
    const colorClass = isRdp
      ? "text-blue-500 dark:text-blue-400"
      : "text-teal-500 dark:text-teal-400";
    const hoverClass = isRdp
      ? "hover:text-blue-600 dark:hover:text-blue-300"
      : "hover:text-teal-600 dark:hover:text-teal-300";
    const icon = isRdp ? <RdpProtocolIcon size={size} aria-hidden /> : <VncProtocolIcon size={size} aria-hidden />;

    return (
      <Tooltip key={key} delayDuration={180}>
        <TooltipTrigger asChild>
          {clickable && onConnectRemoteDesktop ? (
            <button
              type="button"
              aria-label={tooltipText}
              className={`inline-flex shrink-0 items-center justify-center border-0 bg-transparent p-0 transition-colors cursor-pointer ${colorClass} ${hoverClass}`}
              onPointerDown={(e) => e.stopPropagation()}
              onClick={(e) => {
                e.stopPropagation();
                guardHostActivation(e);
                onConnectRemoteDesktop(host, protocol);
              }}
            >
              {icon}
            </button>
          ) : (
            <span
              aria-label={tooltipText}
              className={`inline-flex shrink-0 items-center justify-center border-0 bg-transparent p-0 ${colorClass}`}
            >
              {icon}
            </span>
          )}
        </TooltipTrigger>
        <TooltipContent side="top" className="text-xs">
          {tooltipText}
        </TooltipContent>
      </Tooltip>
    );
  };

  return (
    <>
      {hasSunshine(host) && <SunshineBadge host={host} onConnect={onConnect} iconSize={size} />}
      {isStandaloneRdp && renderIndicator("rdp", "rdp", "RDP", false)}
      {isStandaloneVnc && renderIndicator("vnc", "vnc", "VNC", false)}
      {companionRdp && renderIndicator("companion-rdp", "rdp", t("vault.hosts.connectRdp"), true)}
      {companionVnc && renderIndicator("companion-vnc", "vnc", t("vault.hosts.connectVnc"), true)}
    </>
  );
};
