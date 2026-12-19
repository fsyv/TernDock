import React from "react";
import { Monitor } from "lucide-react";
import { useNativeDesktops } from "../../application/state/nativeDesktops";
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
import { Tooltip, TooltipContent, TooltipTrigger } from "../ui/tooltip";

export interface HostRemoteDesktopIndicatorsProps {
  host: Host;
  size?: number;
  onConnect?: (host: Host) => void;
  onConnectRemoteDesktop?: (host: Host, protocol: RemoteDesktopProtocol) => void;
}

export function NativeDesktopBadge({ id, size }: { id: string; size: number }) {
  const desktop = useNativeDesktops().find(p => p.id === id);
  const { resolvedLocale } = useI18n();
  const label = desktop?.manifest?.name || (resolvedLocale?.startsWith("zh") ? "桌面扩展未启用" : "Desktop extension disabled");
  return <span role="img" aria-label={label} title={label} className={desktop ? "text-primary" : "text-muted-foreground"}>
    <Monitor size={size} />
  </span>;
}

export const HostRemoteDesktopIndicators: React.FC<HostRemoteDesktopIndicatorsProps> = ({
  host,
  size = 14,
  onConnect,
  onConnectRemoteDesktop,
}) => {
  const { t } = useI18n();
  const id = desktopPluginId(host);
  if (id) return <NativeDesktopBadge id={id} size={size} />;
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
