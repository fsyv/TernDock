import React, { useRef, useState } from "react";
import { ChevronDown, RotateCcw } from "lucide-react";
import { estimateSunshineBitrate, NATIVE_MAX_FPS, NATIVE_MAX_PIXELS, normalizeStreamPreferences, normalizeSunshineConfig, type SunshineConfig, VIRTUAL_SECONDARY_ID } from "../../domain/sunshine";
import { clipboardSyncDirections } from "../../domain/nativeGrants";
import { hasNativeAv1Decoder, usesSunshineWebInput } from "../../infrastructure/sunshine/availability";
import type { NativePermissions, SunshineDisplay, SunshineEvent } from "../../infrastructure/sunshine/bridge";
import { cn } from "../../lib/utils";
import { Button } from "../ui/button";
import { Dialog, DialogContent, DialogFooter, DialogTitle } from "../ui/dialog";
import { Input } from "../ui/input";
import { Switch } from "../ui/switch";
import { SunshineSelect } from "./SunshineSelect";
import { releaseShortcut, useSunshineText } from "./useSunshineText";

export type SessionOptionsGroup = "input" | "video" | "audio" | "options";

interface SettingsProps {
  macHost?: boolean;
  application?: boolean;
  child?: boolean;
  native?: NativePermissions;
  receivedSize?: string;
  requestedFps?: number;
  config: SunshineConfig;
  onChange: (patch: SunshineConfig) => void;
  displays?: SunshineDisplay[];
  vddState?: string | null;
  fixedOutput?: string | null;
  inSession?: boolean;
  section?: "display" | "advanced" | "all";
  group?: SessionOptionsGroup;
  requestedBitrate?: number;
  hostMaxBitrate?: number | null;
  activeFormat?: Pick<SunshineEvent, "codec" | "hardware" | "hdr" | "chroma444" | "decoderFallback">;
  disabled?: boolean;
  onDisplayMenuChange?: (open: boolean) => void;
}

type Preferences = Required<SunshineConfig>;
type ToggleKey = { [Key in keyof Preferences]: Preferences[Key] extends boolean ? Key : never }[keyof Preferences];
type ChoiceKey = { [Key in keyof Preferences]: Preferences[Key] extends string ? Key : never }[keyof Preferences];
const sizes = ["1280×720", "1600×900", "1920×1080", "1920×1200", "2560×1440", "2560×1600", "3440×1440", "3840×2160"];
const rates = [30, 60, 90, 120, 144, 165, 240];

export function gameControls(enabled: boolean): SunshineConfig {
  return { gameMode: enabled, remoteKeys: enabled, lockMouse: enabled };
}

export function ScalingSelect({ config, onChange, onDisplayMenuChange, disabled, compact }: SettingsProps & { compact?: boolean }) {
  const text = useSunshineText();
  return (
    <SunshineSelect label={text("画面缩放", "Scaling")} value={config.scaling ?? "fit"}
      disabled={disabled} onOpenChange={onDisplayMenuChange}
      className={compact ? "h-7 w-[104px] border-transparent bg-transparent px-1.5" : "w-auto max-w-[56%]"}
      options={[
        ["fit", text("适应窗口", "Fit")], ["original", text("原始大小", "Actual size")], ["stretch", text("拉伸", "Stretch")],
      ]}
      onChange={value => {
        if (value === "fit" || value === "original" || value === "stretch") onChange({ scaling: value });
      }} />
  );
}

function DisplayControls({ config, onChange, inSession, onDisplayMenuChange, disabled, native, receivedSize, requestedFps }: SettingsProps) {
  const text = useSunshineText();
  const { resolution, width, height, fps, followRefresh } = normalizeStreamPreferences(config, !!native);
  const size = width + "×" + height;
  const maxFps = native ? NATIVE_MAX_FPS : 480;
  // A desktop adapter fits the source into the requested bounds without
  // changing the OS display mode. Keep the user's selection in the menu.
  const actual = native && inSession && (resolution !== 'fixed' || receivedSize !== size) ? receivedSize : undefined;
  const selected = resolution === 'local' ? text("跟随本机", "Local screen") : text("跟随远端", "Remote screen");
  const [custom, setCustom] = useState<"size" | "fps" | null>(null);
  const [error, setError] = useState("");
  const returnFocus = useRef<HTMLButtonElement | null>(null);
  const edit = (field: "size" | "fps", trigger: HTMLButtonElement | null) => {
    returnFocus.current = trigger;
    setError("");
    setCustom(field);
  };
  const menuChanged = (open: boolean) => onDisplayMenuChange?.(open || !!returnFocus.current);
  const sizeLabel = text("分辨率", "Resolution");
  const rateLabel = text("帧率", "Frame rate");
  const customLabel = text("自定义…", "Custom…");
  return (
    <>
      <div className={inSession ? "flex max-w-full items-center gap-1.5" : "grid grid-cols-[1.35fr_1fr] gap-2"}>
        <div className="grid min-w-0 gap-1.5 text-xs text-muted-foreground">
          {!inSession && sizeLabel}
          <SunshineSelect
            label={sizeLabel}
            displayValue={actual}
            description={actual && resolution !== "fixed"
              ? text(`${selected}，当前画面 ${actual}。`, `${selected}. Receiving ${actual}.`)
              : actual ? text(`当前画面 ${actual}。已选上限 ${size}，按远端屏幕比例缩放。`,
                `Receiving ${actual}. The selected limit is ${size}. The remote aspect ratio is preserved.`) : undefined}
            disabled={disabled}
            className={inSession ? "h-7 w-[110px] bg-transparent px-1.5 @min-[38rem]:w-[122px]" : undefined}
            value={resolution === "fixed" ? size : resolution}
            options={[
              ["local", text("跟随本机", "Local screen")],
              ["remote", text("跟随远端", "Remote screen")],
              ...(sizes.includes(size) ? sizes : [size, ...sizes]).map(value => [value, value] as const),
              ["custom", customLabel],
            ]}
            onOpenChange={menuChanged}
            onChange={(value, trigger) => {
              if (value === "custom") return edit("size", trigger);
              if (value === "local" || value === "remote") return onChange({ resolution: value });
              const [width, height] = value.split("×").map(Number);
              onChange({ resolution: "fixed", width, height });
            }}
          />
        </div>
        <div className="grid min-w-0 gap-1.5 text-xs text-muted-foreground">
          {!inSession && rateLabel}
          <SunshineSelect
            label={rateLabel}
            displayValue={native && followRefresh && requestedFps ? `${requestedFps} FPS` : undefined}
            description={native && followRefresh
              ? text(`跟随本机刷新率，最高 ${maxFps} FPS。`, `Display refresh rate, up to ${maxFps} FPS.`) : undefined}
            disabled={disabled}
            className={inSession ? "h-7 w-[88px] bg-transparent px-1.5 @min-[38rem]:w-[96px]" : undefined}
            value={followRefresh ? "auto" : String(fps)}
            options={[
              ["auto", text("跟随本机", "Display Hz")],
              ...(rates.includes(fps) ? rates : [fps, ...rates]).map(rate => [String(rate), rate + " FPS"] as const),
              ["custom", customLabel],
            ]}
            onOpenChange={menuChanged}
            onChange={(value, trigger) => {
              if (value === "custom") return edit("fps", trigger);
              onChange(value === "auto" ? { followRefresh: true } : { fps: Number(value), followRefresh: false });
            }}
          />
        </div>
      </div>
      {custom && (
        <Dialog open onOpenChange={(open) => { if (!open) setCustom(null); }}>
          <DialogContent className="max-w-sm" overlayClassName="bg-black/40" data-sunshine-custom=""
            onCloseAutoFocus={event => {
              event.preventDefault();
              returnFocus.current?.focus({ preventScroll: true });
              returnFocus.current = null;
              onDisplayMenuChange?.(false);
            }}>
            <DialogTitle>{custom === "size" ? text("自定义分辨率", "Custom resolution") : text("自定义帧率", "Custom frame rate")}</DialogTitle>
            <form className="grid gap-4" onInput={() => setError("")} onSubmit={(event) => {
              event.preventDefault();
              event.stopPropagation();
              const data = new FormData(event.currentTarget);
              if (custom === "size") {
                const width = Number(data.get("width"));
                const height = Number(data.get("height"));
                if (native && width * height > NATIVE_MAX_PIXELS) {
                  setError(text("分辨率超过串流上限，请降低宽度或高度，例如 7680×4320。",
                    "This exceeds the stream pixel limit. Reduce the width or height, for example to 7680×4320."));
                  return;
                }
                onChange({ resolution: "fixed", width, height });
              } else {
                onChange({ fps: Number(data.get("rate")), followRefresh: false });
              }
              setCustom(null);
            }}>
              {custom === "size" ? (
                <div className="flex items-center gap-2">
                  <Input autoFocus required type="number" name="width" aria-label={text("宽度", "Width")} min={320} max={8192} step={2} defaultValue={width} />
                  <span>×</span>
                  <Input required type="number" name="height" aria-label={text("高度", "Height")} min={200} max={8192} step={2} defaultValue={height} />
                </div>
              ) : (
                <Input autoFocus required type="number" aria-label={rateLabel} name="rate" min={1} max={maxFps} defaultValue={fps} />
              )}
              {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
              <DialogFooter>
                <Button type="button" variant="ghost" onClick={() => setCustom(null)}>{text("取消", "Cancel")}</Button>
                <Button type="submit">{text("应用", "Apply")}</Button>
              </DialogFooter>
            </form>
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}

function NumberField({ value, label, min, max, onCommit }: {
  value: number; label: string; min: number; max: number; onCommit: (value: number) => void;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  return (
    <label className="flex items-center justify-between gap-2 text-sm">
      {label}
      <Input
        type="number" className="h-8 w-28 text-right text-xs" aria-label={label}
        min={min} max={max} value={draft ?? value}
        onChange={(event) => setDraft(event.target.value)}
        onKeyDown={(event) => {
          if (event.key !== "Enter") return;
          event.preventDefault();
          event.stopPropagation();
          event.currentTarget.blur();
        }}
        onBlur={(event) => {
          const field = event.currentTarget;
          if (draft !== null && field.value && field.validity.valid) onCommit(field.valueAsNumber);
          setDraft(null);
        }}
      />
    </label>
  );
}

function ActiveVideoFormat({ prefs, sample }: { prefs: Preferences; sample?: SettingsProps["activeFormat"] }) {
  const text = useSunshineText();
  if (!sample?.codec) return <p className="text-xs text-muted-foreground" role="status">
    {text("正在确认实际编码和色彩…", "Checking the current codec and color…")}
  </p>;
  const preferred = { auto: text("自动", "Auto"), h264: "H.264", hevc: "HEVC", av1: "AV1" }[prefs.codec];
  const actual = [sample.codec, sample.hardware == null ? null : sample.hardware ? "GPU" : "CPU",
    sample.hdr == null ? null : sample.hdr ? "HDR" : "SDR",
    sample.chroma444 == null ? null : sample.chroma444 ? "4:4:4" : "4:2:0"].filter(Boolean).join(" · ");
  const codecChanged = prefs.codec !== "auto" && sample.codec !== preferred;
  const colorChanged = (prefs.hdr && sample.hdr === false) || (prefs.chroma444 && sample.chroma444 === false);
  return <div className="space-y-1 rounded-md bg-muted/60 p-2 text-xs leading-relaxed" role="status">
    <p className="text-muted-foreground">{text("偏好", "Preferred")} {preferred} · {prefs.hdr ? "HDR" : "SDR"} · {prefs.chroma444 ? "4:4:4" : "4:2:0"}</p>
    <p className="font-medium">{text("当前", "Current")} {actual}</p>
    {sample.decoderFallback
      ? <p>{text("本机播放器已请求兼容画质。请检查本机解码器和显示器设置。",
        "This player requested a compatible format. Check the local decoder and display settings.")}</p>
      : (codecChanged || colorChanged) && <p>{text("本次串流使用兼容格式，偏好已保留。可检查被控端编码器、显卡驱动和当前分辨率、帧率。",
        "This stream uses a compatible format. Your preference is saved. Check the host encoder, graphics driver, resolution and frame rate.")}</p>}
  </div>;
}

function AdvancedSettings({ application, child, native, macHost, config, onChange, displays = [], inSession, vddState, fixedOutput, group: page, requestedBitrate, hostMaxBitrate, activeFormat }: SettingsProps) {
  const text = useSunshineText();
  const mac = usesSunshineWebInput();
  const prefs = normalizeStreamPreferences(config, !!native);
  const macAv1 = mac && prefs.hardware && hasNativeAv1Decoder();
  const savedAv1 = mac && !macAv1 && prefs.codec === "av1";
  if (savedAv1) prefs.codec = native ? "auto" : "h264";
  const suggestedRate = requestedBitrate || estimateSunshineBitrate(prefs);
  const toggle = (key: ToggleKey, label: string, disabled = false) => (
    <label className="flex min-h-8 items-center justify-between gap-2 text-sm">
      <span className={disabled ? "text-muted-foreground" : ""}>{label}</span>
      <Switch
        aria-label={label} checked={prefs[key]} disabled={disabled}
        onCheckedChange={(value) => {
          if (key === "gameMode") return onChange(gameControls(value));
          if (native && key === "hardware" && !value) return onChange({ hardware: false, hdr: false });
          if (key === "hdr" && value) return onChange({ hdr: true, chroma444: false });
          if (key === "chroma444" && value) return onChange({ chroma444: true, hdr: false });
          onChange({ [key]: value });
        }}
      />
    </label>
  );
  function choice<Key extends ChoiceKey>(key: Key, label: string, options: [Preferences[Key], string][]) {
    return (
      <div className="flex items-center justify-between gap-2 text-sm">
        {label}
        <SunshineSelect label={label} value={prefs[key]} options={options} className="w-auto max-w-[56%]"
          onChange={value => onChange({ [key]: value,
            ...(native && key === "codec" && value === "h264" && { hdr: false }) })} />
      </div>
    );
  }
  const auto = text("自动", "Auto");
  const displayOptions = new Map<string, string>([["", auto]]);
  const allowVirtual = vddState === "ready"
    && !displays.some(d => d.active !== false && (d.isVirtual || d.selectable === false));
  if (!fixedOutput && (allowVirtual || prefs.displayId === VIRTUAL_SECONDARY_ID)) {
    displayOptions.set(VIRTUAL_SECONDARY_ID, text("虚拟副屏（保留主屏）", "Virtual secondary display"));
  }
  for (const { id, name, active, selectable } of displays) {
    // Probing the host returns disabled monitors too, while the player can
    // only start a named stream on an active output.
    if (active !== false && selectable !== false && id && !displayOptions.has(id) && (!fixedOutput || id === fixedOutput)) {
      displayOptions.set(id, name || id);
    }
  }
  if (!displayOptions.has(prefs.displayId)) {
    const inactive = displays.find(d => d.id === prefs.displayId && (d.active === false || d.selectable === false));
    displayOptions.set(prefs.displayId, inactive
      ? (inactive.name || inactive.id) + (inactive.active === false
        ? text("（未启用）", " (inactive)") : text("（标识未确认）", " (unconfirmed)"))
      : text("上次使用的屏幕", "Last used display"));
  }
  const hdrUnavailable = mac || !!(native && application) || !prefs.hardware || prefs.codec === "h264";
  const chromaUnavailable = mac || prefs.resolution === "fixed" && (Math.max(prefs.width, prefs.height) > 1920 || Math.min(prefs.width, prefs.height) > 1080)
    || (!prefs.followRefresh && prefs.fps > 60);
  const heading = "mb-2 text-xs font-medium text-muted-foreground";
  const group = page ? "space-y-2" : "space-y-2 border-t border-border/60 pt-3";
  return (
    <div className="flex flex-col gap-4">
      {(!page || page === "options") && <section className={group}>
        <h4 className={heading}>{text("显示", "Display")}</h4>
        {!application && !child && choice("openMode", inSession ? text("下次打开方式", "Open next time in") : text("打开方式", "Open in"), [
          ["tab", text("标签页", "Tab")], ["window", text("独立窗口", "Window")], ["fullscreen", text("全屏", "Full screen")],
        ])}
        <div className="flex items-center justify-between gap-2 text-sm">
          {text("画面缩放", "Scaling")}
          <ScalingSelect config={prefs} onChange={onChange} />
        </div>
        {!inSession && displayOptions.size > 1 &&
          choice("displayId", text("远端屏幕", "Remote display"), [...displayOptions])}
        {(!application || native) && toggle("rememberWindow", text("记住窗口位置", "Remember window position"))}
        {toggle("windowToolbarPinned", text("独立窗口固定工具栏", "Pin toolbar in detached window"))}
        {toggle("toolbarPinned", text("全屏时固定工具栏", "Pin toolbar in fullscreen"))}
        {(!prefs.toolbarPinned || !prefs.windowToolbarPinned) && <p className="text-xs text-muted-foreground">
          {text("未固定时，鼠标在顶部中央稍停即可显示工具栏。", "Hover at the top center to show an unpinned toolbar.")}
        </p>}
      </section>}
      {(!page || page === "video") && <section className={group}>
        {!page && <h4 className={heading}>{text("画质", "Video")}</h4>}
        <div className="grid grid-cols-3 rounded-lg bg-secondary/60 p-1">
          {(["smooth", "balanced", "high"] as const).map((quality, index) => (
            <button type="button" key={quality} aria-pressed={prefs.quality === quality}
              onClick={() => onChange({ quality, bitrate: 0 })}
              className={cn("h-8 rounded-md text-xs transition-colors", prefs.quality === quality ? "bg-background font-medium shadow-sm" : "text-muted-foreground hover:text-foreground")}>
              {[text("流畅", "Smooth"), text("均衡", "Balanced"), text("高清", "Sharp")][index]}
            </button>
          ))}
        </div>
        <label className="flex min-h-8 items-center justify-between text-sm">
          {text("自动码率", "Automatic bitrate")}
          <Switch aria-label={text("自动码率", "Automatic bitrate")} checked={!prefs.bitrate}
            onCheckedChange={(auto) => onChange({ bitrate: auto ? 0 : suggestedRate })} />
        </label>
        <NumberField label={text("码率 (Mbps)", "Bitrate (Mbps)")} min={1} max={1000}
          value={prefs.bitrate || suggestedRate} onCommit={(bitrate) => onChange({ bitrate })} />
        <p className="text-xs text-muted-foreground">
          {prefs.bitrate
            ? text("可设 1–1000 Mbps。选择画质预设会恢复自动码率。", "Set 1–1000 Mbps. A quality preset restores automatic bitrate.")
            : text("自动值随分辨率和帧率调整。直接输入 1–1000 Mbps 可切换为手动。", "Based on resolution and frame rate. Enter 1–1000 Mbps to switch to manual.")}
        </p>
        {!!hostMaxBitrate && hostMaxBitrate < (prefs.bitrate || suggestedRate) && (
          <p className="text-xs text-amber-500">{text("主机报告的码率上限", "Host bitrate limit")} {hostMaxBitrate} Mbps</p>
        )}
        {mac
          ? <>
            {choice("codec", text("视频编码", "Codec"), macAv1
              ? [["auto", auto], ["h264", "H.264"], ["hevc", "HEVC"], ["av1", "AV1"]]
              : [["auto", auto], ["h264", "H.264"], ["hevc", "HEVC"]])}
            <p className="text-xs text-muted-foreground">
              {savedAv1
                ? text("当前无法硬解 AV1，使用兼容编码。已保留 AV1 偏好。", "AV1 hardware decoding is unavailable. Your AV1 preference is saved.")
                : text("自动选择 HEVC 或 H.264。当前使用 SDR 4:2:0。", "Auto selects HEVC or H.264. Video uses SDR 4:2:0.")}
              {!native && (config.hdr || config.chroma444) && text(" 已为其他平台保留色彩设置。", " Color settings are saved for other platforms.")}
            </p>
          </>
          : choice("codec", text("视频编码", "Codec"),
            [["auto", auto], ["h264", "H.264"], ["hevc", "HEVC"], ["av1", "AV1"]])}
        {(native || mac) && inSession && <ActiveVideoFormat prefs={prefs} sample={activeFormat} />}
        {toggle("hardware", text("硬件解码", "Hardware decoding"))}
        {!mac && <>
        {toggle("hdr", "HDR", hdrUnavailable && !prefs.hdr)}
        {hdrUnavailable && !mac && <p className="text-xs text-muted-foreground">{native && application
          ? text("应用窗口使用 SDR 采集。", "Application windows use SDR capture.")
          : text("HDR 需要硬件解码及 HEVC 或 AV1。", "HDR requires hardware decoding and HEVC or AV1.")}</p>}
        {toggle("chroma444", text("4:4:4 色彩", "4:4:4 color"), chromaUnavailable && !prefs.chroma444)}
        {native && !hdrUnavailable && !chromaUnavailable && <p className="text-xs text-muted-foreground">
          {text("HDR 和 4:4:4 不能同时使用。开启其中一项会关闭另一项。",
            "HDR and 4:4:4 are mutually exclusive. Turning one on turns the other off.")}
        </p>}
        {chromaUnavailable && !mac && <p className="text-xs text-muted-foreground">{text("4:4:4 支持最高 1080p、60 FPS 的 SDR 画面。", "4:4:4 supports SDR up to 1080p at 60 FPS.")}</p>}
        </>}
      </section>}
      {(!page || page === "input") && <section className={inSession ? "order-first space-y-2" : group}>
        {!page && <h4 className={heading}>{text("操控", "Input")}</h4>}
        {toggle("viewOnly", text("仅观看", "View only"))}
        {prefs.viewOnly && <p className="text-xs text-muted-foreground">
          {native ? text("仅观看时暂停键鼠控制。", "Keyboard and mouse control is paused.") : text("仅观看时暂停键鼠、手柄和剪贴板同步。关闭后恢复原有设置。",
            "Keyboard, mouse, gamepad and clipboard sync are paused. Turn off view only to resume.")}
        </p>}
        {!native && toggle("gameMode", text("游戏操控", "Game controls"), prefs.viewOnly)}
        {toggle("lockMouse", text("锁定鼠标", "Lock mouse"), prefs.viewOnly)}
        {toggle("remoteKeys", native && mac && macHost
          ? application ? text("原样发送按键（含 ⌘）", "Send physical keys including ⌘")
            : text("原样转发 ⌘ 快捷键", "Forward ⌘ shortcuts directly")
          : native && mac && application ? text("原样发送按键（⌘ 为 Windows 键）", "Send physical keys (⌘ as Windows)")
          : native && mac ? text("将 ⌘ 作为 Windows 键", "Use ⌘ as the Windows key")
          : text("转发系统快捷键", "Forward system shortcuts"), prefs.viewOnly)}
        {!prefs.viewOnly && (prefs.remoteKeys || prefs.lockMouse) && <p className="text-xs text-muted-foreground">{text(`按 ${releaseShortcut()} 释放键鼠`, `Press ${releaseShortcut()} to release input`)}</p>}
        {(!native || native.gamepad) && toggle("gamepad", text("手柄转发", "Gamepad"), prefs.viewOnly)}
        {native?.input && !native.gamepad && <p className="text-xs text-muted-foreground">
          {text("请在连接偏好中开启手柄转发，在被控电脑上检查驱动和手柄权限后重连。",
            "Gamepad input is not enabled for this connection. Enable forwarding in Connection preferences, check the host driver and access, then reconnect.")}
        </p>}
        {prefs.gamepad && (!native || native.gamepad) && (!mac ||
          (typeof Gamepad !== 'undefined' && 'vibrationActuator' in Gamepad.prototype)
          ? toggle("rumble", text("手柄振动", "Vibration"), prefs.viewOnly)
          : <p className="text-xs text-muted-foreground">
            {text("当前系统不支持手柄振动。", "Gamepad vibration is unavailable on this system.")}
          </p>)}
        {(!native || clipboardSyncDirections(prefs.extra, native.extra)) &&
          toggle("clipboard", text("剪贴板同步", "Sync clipboard"), !native && prefs.viewOnly)}
      </section>}
      {(!page || page === "audio") && <section className={group}>
        {!page && <h4 className={heading}>{text("声音", "Sound")}</h4>}
        {toggle("audio", text("播放远端声音", "Play remote audio"))}
        {prefs.audio && <label className="flex items-center justify-between gap-2 text-sm">
          {native && mac && application && inSession ? text("应用共享音量", "Shared app volume") : text("音量", "Volume")}
          <input className="min-w-0 flex-1 accent-primary" type="range" min={0} max={100} value={prefs.volume} onChange={(event) => onChange({ volume: event.target.valueAsNumber })} />
          <span className="w-10 text-right text-xs tabular-nums">{prefs.volume}%</span>
        </label>}
        {native && !mac && <div className="flex items-center justify-between gap-2 text-sm">
          {text("声道", "Channels")}
          <SunshineSelect label={text("声道", "Channels")} value={String(prefs.channels)}
            options={[["2", text("立体声", "Stereo")], ["6", "5.1"], ["8", "7.1"]]}
            onChange={value => onChange({ channels: value === "6" ? 6 : value === "8" ? 8 : 2 })} />
        </div>}
        {!native && <>
        {mac && <p className="text-xs text-muted-foreground">{text("麦克风请在连接后从「更多」中手动开启。", "To use your microphone, open More after connecting.")}</p>}
        {toggle("hostAudio", text("主机同时播放声音", "Also play on host"))}
        {!mac && toggle("microphone", text("麦克风", "Microphone"), prefs.viewOnly)}
        {!mac && prefs.viewOnly && <p className="text-xs text-muted-foreground">
          {text("仅观看时暂停麦克风。", "Microphone is paused in view only mode.")}
        </p>}
        </>}
      </section>}
      {(!page || page === "options") && <section className={page ? "space-y-2 border-t border-border/60 pt-3" : group}>
        <h4 className={heading}>{text("其他", "Other")}</h4>
        {toggle("autoReconnect", text("自动重连", "Auto reconnect"))}
        {native && prefs.autoReconnect && <p className="text-xs text-muted-foreground">
          {text("被控端已启用待命的可信设备可在短暂断网后重连。被控端开启自动恢复待命后，切换桌面时最多等待 3 分钟。暂停或主动断开将取消重连。", "Automatic recovery requires a trusted device and host standby. Remote retries brief network interruptions and, with automatic standby enabled, waits up to 3 minutes for the same desktop to unlock. Pausing or disconnecting cancels recovery.")}
        </p>}
        {toggle("statistics", text("显示性能统计", "Show statistics"))}
        {!inSession && <NumberField value={prefs.port} label={text("连接端口", "Port")} min={1} max={65535} onCommit={(port) => onChange({ port })} />}
        {!native && <Button type="button" size="sm" variant="ghost" className="w-full gap-1.5 text-xs text-muted-foreground"
          onClick={() => onChange(normalizeSunshineConfig({ enabled: true, defaultConnect: prefs.defaultConnect, port: prefs.port, viewOnly: prefs.viewOnly }))}>
          <RotateCcw size={13} /> {text("重置此主机的串流设置", "Reset streaming settings for this host")}
        </Button>}
      </section>}
    </div>
  );
}

export function SunshineSettings(props: SettingsProps) {
  const text = useSunshineText();
  const [expanded, setExpanded] = useState(false);
  if (props.section === "display") return <DisplayControls {...props} />;
  if (props.section === "advanced") return <AdvancedSettings {...props} />;
  return (
    <div className="space-y-3">
      <DisplayControls {...props} />
      <button type="button" className="flex w-full items-center justify-between py-1 text-sm font-medium hover:text-primary" aria-expanded={expanded}
        onClick={() => setExpanded(!expanded)}>
        {text("更多设置", "More settings")}
        <ChevronDown size={15} className={cn("transition-transform", expanded && "rotate-180")} />
      </button>
      {expanded && <AdvancedSettings {...props} />}
    </div>
  );
}
