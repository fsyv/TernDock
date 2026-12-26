import { useEffect, useState, type Dispatch, type SetStateAction } from "react";
import { CheckCircle2, CircleAlert, Loader2, Monitor, Radar, RefreshCw } from "lucide-react";
import type { Host } from "../../types";
import { getSunshinePort, normalizeSunshineConfig, type SunshineConfig } from "../../domain/sunshine";
import { clearApplicationCache } from "../../infrastructure/sunshine/applications";
import { sunshine } from "../../infrastructure/sunshine/bridge";
import { Button } from "../ui/button";
import { SunshinePairDialog } from "./SunshinePairDialog";
import { SunshineSettings } from "./SunshineSettings";
import { useSunshineText } from "./useSunshineText";

type Peer = Awaited<ReturnType<typeof sunshine.discover>>[number];
type Info = Awaited<ReturnType<typeof sunshine.probe>>;
type SetHost = Dispatch<SetStateAction<Host>>;

function withConfig(host: Host, patch: SunshineConfig): Host {
  const config = normalizeSunshineConfig({
    ...host.sunshineConfig, port: getSunshinePort(host), ...patch, enabled: true,
  });
  return {
    ...host, sunshineConfig: config,
    ...(host.protocol === "sunshine" ? { port: config.port } : {}),
  };
}

function Discovery({ setForm }: { setForm: SetHost }) {
  const text = useSunshineText();
  const [peers, setPeers] = useState<Peer[]>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const discover = async () => {
    setBusy(true);
    setError("");
    setPeers(undefined);
    try {
      setPeers(await sunshine.discover());
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="space-y-1">
      <Button type="button" className="h-7 gap-1.5 px-0 text-xs" variant="link" disabled={busy} onClick={discover}>
        {busy ? <Loader2 size={14} className="animate-spin" /> : <Radar size={14} />}
        {busy ? text("正在查找主机…", "Searching…") : text("查找局域网主机", "Find hosts on this network")}
      </Button>
      {error && <p role="alert" className="break-words text-xs text-destructive">{error}</p>}
      {peers && <div className="space-y-1 rounded-lg border p-1">
        {peers.length === 0
          ? <p className="p-2 text-xs text-muted-foreground">{text("未发现主机。可以在上方直接输入地址。", "No hosts found. You can enter an address above.")}</p>
          : <div className="max-h-40 overflow-auto">
            {peers.map(({ name, address, port }) => (
              <button type="button" key={address + ":" + port} className="flex w-full items-center gap-2 rounded-md p-2 text-left hover:bg-secondary"
                onClick={() => {
                  setForm((prev) => withConfig({ ...prev, hostname: address, label: prev.label || name }, { port }));
                  setPeers(undefined);
                }}>
                <Monitor size={15} />
                <span className="min-w-0 text-xs">
                  <span className="block truncate font-medium">{name || address}</span>
                  <span className="block truncate text-muted-foreground">{address} · {port}</span>
                </span>
              </button>
            ))}
          </div>}
        <Button type="button" size="sm" variant="ghost" className="h-7 w-full text-xs" onClick={() => setPeers(undefined)}>
          {text("收起", "Dismiss")}
        </Button>
      </div>}
    </div>
  );
}

export function SunshineHostFields({ form, setForm, onPaired }: { form: Host; setForm: SetHost; onPaired?: () => void }) {
  const text = useSunshineText();
  const [result, setResult] = useState<{ endpoint: string; info?: Info; error?: string; stored?: boolean }>();
  const [revision, setRevision] = useState(0);
  const [pairing, setPairing] = useState(false);
  const [confirmForget, setConfirmForget] = useState(false);
  const [forgetting, setForgetting] = useState(false);
  const hostId = form.id;
  const port = getSunshinePort(form);
  const address = form.hostname.trim();
  const endpoint = JSON.stringify([hostId, address, port, revision]);
  const current = result?.endpoint === endpoint ? result : undefined;
  const info = current?.info;
  const hasSavedPairing = info?.paired || info?.pairingRejected || current?.stored;

  useEffect(() => {
    setConfirmForget(false);
    if (!address) return;
    let ignore = false;
    const timer = setTimeout(async () => {
      try {
        const response = await sunshine.probe(hostId, address, port);
        if (!ignore) setResult({ endpoint, info: response });
      } catch (cause) {
        const stored = await sunshine.hasPairing(hostId).catch(() => false);
        if (!ignore) setResult({ endpoint, stored, error: cause instanceof Error ? cause.message : String(cause) });
      }
    }, 500);
    return () => {
      ignore = true;
      clearTimeout(timer);
    };
  }, [hostId, address, port, endpoint]);

  const refresh = () => setRevision((value) => value + 1);
  const forget = async () => {
    setForgetting(true);
    try {
      await sunshine.forget(hostId);
      void clearApplicationCache(hostId).catch(console.error);
      refresh();
    } catch (cause) {
      setResult({ endpoint, info, error: cause instanceof Error ? cause.message : String(cause) });
    } finally {
      setConfirmForget(false);
      setForgetting(false);
    }
  };

  return (
    <div className="space-y-3" data-testid="sunshine-host">
      <Discovery setForm={setForm} />
      {address && (
        <div className="space-y-1 rounded-lg bg-secondary/50 px-3 py-2">
          <div className="flex min-h-7 items-center gap-1.5 text-xs" role="status">
            {!current ? <>
              <Loader2 size={13} className="animate-spin" />
              {text("正在检查主机…", "Checking host…")}
            </> : <>
              {info?.pairingRejected
                ? <CircleAlert size={14} className="shrink-0 text-amber-500" />
                : info && <CheckCircle2 size={14} className="shrink-0 text-emerald-500" />}
              <span className="min-w-0 flex-1 truncate" title={info?.name}>
                {info
                  ? (info.name || address) + " · " + (info.pairingRejected ? text("需要重新配对", "Pair again to connect")
                    : info.paired ? text("已配对", "Paired") : text("未配对", "Unpaired"))
                  : text("无法连接主机", "Host unavailable")}
              </span>
              {hasSavedPairing && <Button type="button" variant="ghost" size="sm" className="h-7 px-2 text-xs text-muted-foreground" onClick={() => setConfirmForget(true)}>{text("忘记配对", "Forget")}</Button>}
              {info && !info.paired && <Button type="button" size="sm" className="h-7 px-2 text-xs" onClick={() => setPairing(true)}>{info.pairingRejected ? text("重新配对", "Pair again") : text("配对", "Pair")}</Button>}
              <Button type="button" aria-label={text("重新检查", "Check again")} variant="ghost" size="icon" className="size-7" onClick={refresh}>
                <RefreshCw size={13} />
              </Button>
            </>}
          </div>
          {current?.error && <p className="break-words text-xs text-muted-foreground">{current.error}</p>}
          {info && !info.paired && <p className="text-xs text-muted-foreground">
            {text("需要通过 RDP 配对？先保存主机，再双击 Sunshine 连接。配对期间可以切换标签页。",
              "Pairing via RDP? Save this host first, then open the Sunshine connection to pair while switching tabs.")}
          </p>}
          {confirmForget && hasSavedPairing && (
            <div className="space-y-2 border-t pt-2">
              <p className="text-xs">{text("立即移除本机的配对记录？下次连接需要重新配对。", "Remove this pairing now? You’ll need to pair again to connect.")}</p>
              <div className="flex justify-end gap-1">
                <Button type="button" size="sm" variant="ghost" disabled={forgetting} onClick={() => setConfirmForget(false)}>{text("取消", "Cancel")}</Button>
                <Button type="button" size="sm" variant="destructive" disabled={forgetting} onClick={forget}>{text("忘记配对", "Forget")}</Button>
              </div>
            </div>
          )}
        </div>
      )}
      <SunshineSettings config={{ ...form.sunshineConfig, port }} displays={info?.displays}
        vddState={info?.vddState} fixedOutput={info?.captureOutputId}
        onChange={(patch) => setForm((prev) => withConfig(prev, patch))} />
      {pairing && <SunshinePairDialog host={form} onClose={() => setPairing(false)}
        onPaired={() => { onPaired?.(); setPairing(false); refresh(); }} />}
    </div>
  );
}

