import { Sun } from "lucide-react";
import type { Host } from "../../types";
import { hasSunshine, sunshineConnection } from "../../domain/sunshine";
import { isSunshineAvailable } from "../../infrastructure/sunshine/availability";
import { getProtocolBadgeClass } from "../protocolVisuals";
import { useSunshineText } from "../sunshine/useSunshineText";

interface SunshineBadgeProps {
  host: Host;
  onConnect?: (host: Host) => void;
  iconSize?: number;
}

export function SunshineBadge({ host, onConnect, iconSize }: SunshineBadgeProps) {
  const text = useSunshineText();
  if (!hasSunshine(host)) return null;
  const companion = host.protocol !== "sunshine";
  const available = isSunshineAvailable();
  const description = !available
    ? text("Sunshine 暂仅支持 Windows", "Sunshine currently requires Windows")
    : companion ? text("连接 Sunshine 桌面", "Connect to Sunshine desktop") : "Sunshine";
  const style = iconSize
    ? "inline-flex shrink-0 items-center justify-center text-amber-500 dark:text-amber-400"
    : "inline-flex shrink-0 items-center gap-0.5 rounded-md border px-1.5 text-[10px] font-semibold leading-4 " + getProtocolBadgeClass("sunshine");
  const label = <><Sun size={iconSize ?? 10} aria-hidden />{!iconSize && (companion ? "+Sunshine" : "Sunshine")}</>;
  return available && companion && onConnect ? (
    <button type="button" className={style + " hover:brightness-110"} title={description} aria-label={description}
      onPointerDown={(event) => event.stopPropagation()}
      onDoubleClick={(event) => event.stopPropagation()}
      onKeyDown={(event) => event.stopPropagation()}
      onClick={(event) => { event.stopPropagation(); onConnect(sunshineConnection(host)); }}>
      {label}
    </button>
  ) : <span title={description} aria-label={description} className={style}>{label}</span>;
}

