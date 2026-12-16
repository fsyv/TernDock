import { useCallback, useEffect, useRef, useState } from "react";
import { Check, Copy, ExternalLink, Loader2, Sun } from "lucide-react";
import type { Host } from "../../types";
import { getSunshinePort } from "../../domain/sunshine";
import { sunshine } from "../../infrastructure/sunshine/bridge";
import { useAppLockBridge } from "../../application/state/useAppLockBridge";
import { usePairingHandoff } from "../../application/state/sunshinePairing";
import { normalizeRuntimeAppLockState } from "../../application/state/useAppLockRuntime";
import { Button } from "../ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "../ui/dialog";
import { useSunshineText } from "./useSunshineText";

interface SunshinePairDialogProps {
  host: Host;
  onPaired: () => void;
  onClose: () => void;
  /** Keep the pending request mounted while another tab is in the foreground. */
  inTab?: boolean;
  tabId?: string;
  visible?: boolean;
}

export function SunshinePairDialog({ host, onPaired, onClose, inTab, tabId, visible = true }: SunshinePairDialogProps) {
  const text = useSunshineText();
  const [attempt, setAttempt] = useState(0);
  const [pending, setPending] = useState<{ code: string; name: string }>();
  const pin = pending?.code;
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState("");
  const [actionError, setActionError] = useState("");
  const [paired, setPaired] = useState(false);
  const { onRuntimeStateChanged } = useAppLockBridge();
  const pairedCallback = useRef(onPaired);
  const hostId = host.id;
  const address = host.hostname.trim();
  const port = getSunshinePort(host);
  const retry = useCallback(() => {
    setError("");
    setAttempt(n => n + 1);
  }, []);
  const switchToRdp = usePairingHandoff(inTab && error !== 'locked' ? tabId : undefined,
    address, pending, paired, error ? retry : undefined);

  useEffect(() => {
    pairedCallback.current = onPaired;
  }, [onPaired]);

  useEffect(() => {
    if (paired && visible) pairedCallback.current();
  }, [paired, visible]);

  useEffect(() => {
    let stopped = false;
    let active = false;
    const attemptId = crypto.randomUUID();
    const timer = setTimeout(async () => {
      setCopied(false);
      setActionError("");
      setError("");
      setPending(undefined);
      try {
        const code = await sunshine.pin();
        if (stopped) return;
        // Match the pending device shown by Foundation without exposing the PIN.
        setPending({ code, name: "TernDock-" + attemptId.slice(0, 8).toUpperCase() });
        active = true;
        await sunshine.pair(hostId, address, port, code, attemptId);
      } catch (cause) {
        if (!stopped) {
          setPending(undefined);
          setError(cause instanceof Error ? cause.message : String(cause));
        }
        return;
      } finally {
        active = false;
      }
      if (!stopped) {
        setPending(undefined);
        setPaired(true);
      }
    }, 0);
    const unsubscribe = onRuntimeStateChanged(state => {
      if (!normalizeRuntimeAppLockState(state).locked) return;
      stopped = true;
      clearTimeout(timer);
      setPending(undefined);
      setPaired(false);
      if (active) {
        active = false;
        void sunshine.cancelPair(hostId, attemptId).catch(() => undefined);
      }
      setError("locked");
    });
    return () => {
      unsubscribe();
      stopped = true;
      clearTimeout(timer);
      if (active) void sunshine.cancelPair(hostId, attemptId).catch(() => undefined);
    };
  }, [address, hostId, port, attempt, onRuntimeStateChanged]);

  const Title = inTab ? "h2" : DialogTitle;
  const Description = inTab ? "p" : DialogDescription;
  const body = (
    <>
        <Title className="flex items-center gap-2 text-base font-semibold">
          <Sun size={18} className="text-amber-500" />
          {text("配对 Sunshine", "Pair with Sunshine")}
        </Title>
        <Description className="break-words text-sm text-muted-foreground">
          <strong className="mb-2 block font-medium text-foreground">{host.label && host.label !== address ? host.label + ' · ' : ''}{address}</strong>
          {pending && text("在远端打开 Sunshine → 连接设备，选择以下请求并输入配对码。", "On the host, open Sunshine → Connect device. Choose this request and enter the pairing PIN.")}
          {pending && <span data-testid="sunshine-pair-request" className="mt-2 block select-text font-mono font-semibold text-foreground">{pending.name}</span>}
        </Description>
        {paired ? (
          <p role="status" className="text-sm text-emerald-600">{text("配对成功", "Paired")}</p>
        ) : error ? (
          <p role="alert" className="break-words text-sm text-destructive">
            {error === "locked" ? text("锁定时配对已取消，请重新配对。", "Pairing was cancelled when the app locked. Try again.")
              : error}
          </p>
        ) : (
          <>
            <div className="relative flex h-20 items-center justify-center rounded-lg bg-secondary/60">
              {pin ? <>
                <span className="select-text pl-3 font-mono text-4xl font-semibold tracking-[.3em]">{pin}</span>
                <Button type="button" variant="ghost" size="icon" className="absolute right-2" aria-label={text("复制 PIN 码", "Copy PIN")}
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(pin);
                      setCopied(true);
                      setActionError("");
                    } catch {
                      setActionError(text("请选中 PIN 码手动复制。", "Select the PIN to copy it manually."));
                    }
                  }}>
                  {copied ? <Check size={15} /> : <Copy size={15} />}
                </Button>
              </> : <Loader2 className="animate-spin" size={18} />}
            </div>
            <p role="status" className="flex items-center justify-center gap-2 text-xs text-muted-foreground">
              <Loader2 size={13} className="animate-spin" /> {text("等待主机确认", "Waiting for approval")}
            </p>
            {inTab && pending && <p className="text-center text-xs leading-relaxed text-muted-foreground">
              {switchToRdp
                ? text("在 RDP 顶部可查看 PIN。如果登录时请求中断，可直接在那里重新配对。", "View the PIN in the RDP toolbar. If signing in interrupts the request, retry there.")
                : text("切换标签页不会中断配对。此码仅用于 Sunshine 配对。", "Pairing stays active when you switch tabs. This PIN is only for Sunshine.")}
            </p>}
            {pending && switchToRdp && <Button type="button" size="sm" onClick={switchToRdp.open} className="min-w-0">
              <span className="truncate">{switchToRdp.connected
                ? text("切到 RDP 配对", "Pair via RDP")
                : text("打开 RDP 配对", "Connect via RDP")} · {switchToRdp.label || address}</span>
            </Button>}
            {actionError && <p role="alert" className="text-xs text-destructive">{actionError}</p>}
          </>
        )}
        {!paired && <div className="flex justify-end gap-2">
          <Button type="button" variant="outline" size="sm" onClick={onClose}>{text("取消", "Cancel")}</Button>
          {error
            ? <Button type="button" size="sm" onClick={retry}>{text("重新配对", "Try again")}</Button>
            : <Button type="button" size="sm" className="gap-1.5" disabled={!pin}
                onClick={() => void sunshine.openPairPage(address, port).catch((cause) => setActionError(String(cause)))}>
                {text("打开配对页面", "Open pairing page")} <ExternalLink size={13} />
              </Button>}
        </div>}
    </>
  );
  if (inTab) return visible ? (
    <section data-section="sunshine-pair" className="grid w-full max-w-sm gap-4 rounded-xl border bg-background p-6 shadow-sm">
      {body}
    </section>
  ) : null;
  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose(); }}>
      <DialogContent className="max-w-sm" overlayClassName="bg-black/40">{body}</DialogContent>
    </Dialog>
  );
}

