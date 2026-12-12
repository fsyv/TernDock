import { useEffect, useRef, useState } from "react";
import { Check, Copy, ExternalLink, Loader2, Sun } from "lucide-react";
import type { Host } from "../../types";
import { getSunshinePort } from "../../domain/sunshine";
import { sunshine } from "../../infrastructure/sunshine/bridge";
import { useAppLockBridge } from "../../application/state/useAppLockBridge";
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
  visible?: boolean;
}

export function SunshinePairDialog({ host, onPaired, onClose, inTab, visible = true }: SunshinePairDialogProps) {
  const text = useSunshineText();
  const [attempt, setAttempt] = useState(0);
  const [pin, setPin] = useState("");
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState("");
  const [actionError, setActionError] = useState("");
  const [paired, setPaired] = useState(false);
  const { onRuntimeStateChanged } = useAppLockBridge();
  const pairedCallback = useRef(onPaired);
  const hostId = host.id;
  const address = host.hostname.trim();
  const port = getSunshinePort(host);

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
      setPin("");
      try {
        const code = await sunshine.pin();
        if (stopped) return;
        setPin(code);
        active = true;
        await sunshine.pair(hostId, address, port, code, attemptId);
      } catch (cause) {
        if (!stopped) {
          setPin("");
          setError(cause instanceof Error ? cause.message : String(cause));
        }
        return;
      } finally {
        active = false;
      }
      if (!stopped) {
        setPin("");
        setPaired(true);
      }
    }, 0);
    const unsubscribe = onRuntimeStateChanged(state => {
      if (!normalizeRuntimeAppLockState(state).locked) return;
      stopped = true;
      clearTimeout(timer);
      setPin("");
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
          {inTab
            ? text("在浏览器或 RDP 中打开主机的 Sunshine，选择「连接设备」并输入 PIN。切换标签不会取消配对。", "Open Sunshine in your browser or RDP, choose Connect device and enter the PIN. You can switch tabs while pairing.")
            : text("请在主机的 Sunshine 管理页面输入此 PIN 码，完成后会自动继续。", "Enter this PIN on the host’s Sunshine pairing page. This window will close once paired.")}
          <strong className="mt-1 block font-medium text-foreground">{address}</strong>
        </Description>
        {error ? (
          <p role="alert" className="break-words text-sm text-destructive">
            {error === "locked" ? text("锁定时配对已取消，请重新配对。", "Pairing was cancelled when the app locked. Try again.")
              : /error sending request|超时|timed? ?out/i.test(error)
              ? text("主机未完成配对。请检查 Sunshine 是否在线，然后重新配对并输入新的 PIN。", "Pairing did not finish. Check that Sunshine is online, retry and use the new PIN.")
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
            {actionError && <p role="alert" className="text-xs text-destructive">{actionError}</p>}
          </>
        )}
        <div className="flex justify-end gap-2">
          <Button type="button" variant="outline" size="sm" onClick={onClose}>{text("取消", "Cancel")}</Button>
          {error
            ? <Button type="button" size="sm" onClick={() => setAttempt(attempt + 1)}>{text("重新配对", "Try again")}</Button>
            : <Button type="button" size="sm" className="gap-1.5" disabled={!pin}
                onClick={() => void sunshine.openPairPage(address, port).catch((cause) => setActionError(String(cause)))}>
                {text("打开配对页面", "Open pairing page")} <ExternalLink size={13} />
              </Button>}
        </div>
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

