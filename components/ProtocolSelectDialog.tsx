import { Plug } from "lucide-react";
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { useI18n } from "../application/i18n/I18nProvider";
import { formatHostPort } from "../domain/host";
import { hostChoices, isValidPort } from "../domain/protocols/builtins";
import { isSunshineAvailable } from "../infrastructure/sunshine/availability";
import { useSunshineText } from "./sunshine/useSunshineText";
import { isPluginHostProtocol } from "../domain/pluginConnection";
import {
  resolveHostDefaultConnectProtocol,
} from "../domain/remoteDesktop";
import { cn } from "../lib/utils";
import { Host, HostProtocol } from "../types";
import {
  getProtocolOptionCardClass,
  getProtocolVisualStyle,
  PROTOCOL_OPTION_SUBTITLE_IDLE_CLASS,
  PROTOCOL_OPTION_SUBTITLE_SELECTED_CLASS,
  PROTOCOL_OPTION_TITLE_IDLE_CLASS,
  PROTOCOL_OPTION_TITLE_SELECTED_CLASS,
  type ProtocolVisualKey,
} from "./protocolVisuals";
import { Button } from "./ui/button";
import { Input } from "./ui/input";

interface ProtocolOption {
  protocol: HostProtocol;
  port: number;
  label: string;
  description: string;
  enabled: boolean;
}

interface ProtocolSelectDialogProps {
  host: Host;
  onSelect: (protocol: HostProtocol, port: number, rememberDefault?: boolean) => void;
  onCancel: () => void;
}

const ProtocolSelectDialog: React.FC<ProtocolSelectDialogProps> = ({
  host,
  onSelect,
  onCancel,
}) => {
  const { t } = useI18n();
  const text = useSunshineText();

  const protocolOptions = useMemo<ProtocolOption[]>(() => {
    const options: ProtocolOption[] = [];
    const pluginOption = isPluginHostProtocol(host.protocol) && host.pluginConnection
      ? {
        protocol: host.protocol,
        port: host.port || 22,
        label: host.pluginConnection.providerId,
        description: host.pluginConnection.providerId,
        enabled: true,
      } satisfies ProtocolOption
      : null;

    if (pluginOption) options.push(pluginOption);

    for (const choice of hostChoices(host)) {
      const enabled = choice.protocol !== "sunshine" || isSunshineAvailable();
      options.push({
        ...choice,
        enabled,
        description: enabled ? choice.description : text("当前客户端不支持 Sunshine", "Sunshine is unavailable on this client"),
      });
    }

    return options;
  }, [host, text]);

  const [ports, setPorts] = useState<Partial<Record<HostProtocol, string>>>({});

  const [selectedProtocol, setSelectedProtocol] = useState<HostProtocol>(() => {
    if (isPluginHostProtocol(host.protocol)) {
      return protocolOptions[0]?.protocol || host.protocol;
    }
    const defaultProto = resolveHostDefaultConnectProtocol(host);
    if (protocolOptions.some((opt) => opt.protocol === defaultProto)) {
      return defaultProto;
    }
    return protocolOptions[0]?.protocol || "ssh";
  });
  const [rememberDefault, setRememberDefault] = useState(false);

  const selected = protocolOptions.find(option => option.protocol === selectedProtocol);
  const draft = ports[selectedProtocol] ?? String(selected?.port ?? "");
  const port = /^\d+$/.test(draft) ? Number(draft) : NaN;
  const canConnect = !!selected?.enabled && isValidPort(port);
  const canRememberDefault =
    !isPluginHostProtocol(host.protocol) && protocolOptions.filter(option => option.enabled).length >= 2;

  const handleContinue = useCallback(() => {
    if (canConnect) onSelect(selectedProtocol, port, rememberDefault);
  }, [canConnect, onSelect, selectedProtocol, port, rememberDefault]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing) return;
      if (event.key === "Escape") {
        event.preventDefault();
        onCancel();
      } else if (event.key === "Enter" && !event.repeat) {
        const target = event.target as HTMLElement | null;
        if (target?.tagName === "BUTTON") return;
        event.preventDefault();
        handleContinue();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [handleContinue, onCancel]);

  const hostEndpoint = isPluginHostProtocol(selectedProtocol) || !canConnect
    ? host.hostname
    : formatHostPort(host.hostname, port);

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center" onClick={onCancel}>
      <div
        role="dialog" aria-modal="true" aria-labelledby="protocol-select-title"
        className="w-[560px] max-w-[90vw] max-h-[90vh] overflow-y-auto bg-background border border-border rounded-2xl animate-in fade-in-0 zoom-in-95 duration-200"
        style={{
          boxShadow:
            "0 25px 50px -12px rgba(0, 0, 0, 0.25), 0 12px 24px -8px rgba(0, 0, 0, 0.15)",
        }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="px-6 py-4 border-b border-border/50">
          <div className="flex items-center gap-2 min-w-0">
            <Plug size={18} className="shrink-0 text-foreground" />
            <div className="min-w-0">
              <h2 id="protocol-select-title" className="text-base font-semibold truncate">
                {t("quickConnect.connectTitle", {
                  host: host.label?.trim() || host.hostname,
                })}
              </h2>
              <p className="text-xs text-muted-foreground font-mono truncate">{hostEndpoint}</p>
            </div>
          </div>
        </div>

        <div className="px-6 py-4">
          <div className="space-y-4">
            <h3 className="text-sm font-medium">{t("protocolSelect.chooseProtocol")}</h3>
            <div className="space-y-3">
              {protocolOptions.map((option) => {
                const isSelected = selectedProtocol === option.protocol;
                const visual = isPluginHostProtocol(option.protocol)
                  ? {
                    icon: <Plug size={18} />,
                    selected: "bg-primary text-primary-foreground shadow-sm",
                    idle: "bg-secondary text-muted-foreground",
                  }
                  : getProtocolVisualStyle(option.protocol as ProtocolVisualKey);
                const showPort = option.enabled && !isPluginHostProtocol(option.protocol);
                return (
                  <div key={option.protocol} className="relative">
                    <button
                      type="button"
                      aria-pressed={isSelected}
                      data-state={isSelected ? "active" : "inactive"}
                      data-protocol={option.protocol}
                      disabled={!option.enabled}
                      className={cn(getProtocolOptionCardClass(isSelected), showPort && "pr-36", !option.enabled && "cursor-not-allowed opacity-60")}
                      onClick={() => setSelectedProtocol(option.protocol)}
                    >
                      <div className="flex items-center gap-3 min-w-0">
                        <div
                          className={cn(
                            "h-10 w-10 shrink-0 rounded-lg flex items-center justify-center transition-colors",
                            isSelected ? visual.selected : visual.idle,
                          )}
                        >
                          {visual.icon}
                        </div>
                        <div className="min-w-0 break-words">
                          <div
                            className={
                              isSelected
                                ? PROTOCOL_OPTION_TITLE_SELECTED_CLASS
                                : PROTOCOL_OPTION_TITLE_IDLE_CLASS
                            }
                          >
                            {option.label}
                          </div>
                          <div
                            className={
                              isSelected
                                ? PROTOCOL_OPTION_SUBTITLE_SELECTED_CLASS
                                : PROTOCOL_OPTION_SUBTITLE_IDLE_CLASS
                            }
                          >
                            {option.description}
                          </div>
                        </div>
                      </div>
                    </button>
                    {showPort && (
                      <label className="absolute right-4 top-1/2 -translate-y-1/2 flex items-center gap-2">
                        <span className="text-xs text-muted-foreground">{t("protocolSelect.port")}</span>
                        <Input
                          type="number"
                          aria-label={option.label + " " + t("protocolSelect.port")}
                          aria-invalid={isSelected && !canConnect}
                          value={ports[option.protocol] ?? String(option.port)}
                          onFocus={() => setSelectedProtocol(option.protocol)}
                          onChange={event => {
                            const value = event.currentTarget.value;
                            setSelectedProtocol(option.protocol);
                            setPorts(previous => ({ ...previous, [option.protocol]: value }));
                          }}
                          className="w-20 h-7 px-1 text-xs text-center aria-invalid:border-destructive"
                          min={1}
                          max={65535}
                        />
                      </label>
                    )}
                  </div>
                );
              })}
            </div>
          </div>
        </div>

        {canRememberDefault && (
          <div className="px-6 pb-3">
            <label className="inline-flex items-center gap-2 text-xs text-muted-foreground hover:text-foreground cursor-pointer select-none">
              <input
                type="checkbox"
                checked={rememberDefault}
                onChange={(e) => setRememberDefault(e.target.checked)}
                className="h-3.5 w-3.5 rounded border border-border accent-primary cursor-pointer"
              />
              <span>{t("protocolSelect.rememberDefault")}</span>
            </label>
          </div>
        )}

        <div className="px-6 py-4 border-t border-border/50 flex items-center justify-between">
          <Button variant="secondary" onClick={onCancel}>
            {t("common.close")}
          </Button>
          <Button onClick={handleContinue} disabled={!canConnect}>{t("common.continue")}</Button>
        </div>
      </div>
    </div>
  );
};

export default ProtocolSelectDialog;
