import { Gamepad2, Mic } from 'lucide-react';
import { useI18n } from '../../application/i18n/I18nProvider';
import { type ControllerSample, useNativeDeviceChecks } from '../../application/state/useNativeDeviceChecks';
import { resolveSettingsPlatform } from '../../domain/settingsSearchCatalog';
import { Button } from '../ui/button';

// XInput flags 10 and 11 are reserved.
const names = ['↑', '↓', '←', '→', 'Start', 'Back', 'LS', 'RS', 'LB', 'RB', '', '', 'A', 'B', 'X', 'Y'];

function Controller({ sample, zh, vibrate }: {
  sample: ControllerSample; zh: boolean; vibrate: (slot: number) => Promise<void>;
}) {
  const pressed = names.filter((name, bit) => name && (sample.buttons & (1 << bit)) !== 0);
  const [lt, rt] = sample.triggers.map(value => Math.round(value * 100 / 255) + '%');
  const [lx, ly, rx, ry] = sample.axes.map(value => Math.round(value * 100 / 32768));
  return <div className="space-y-1 rounded-md border p-2 tabular-nums">
    <div className="flex flex-wrap items-center justify-between gap-1">
      <span>{zh ? '手柄' : 'Gamepad'} {sample.slot + 1}</span>
      {sample.vibration === false
        ? <span className="text-muted-foreground">{zh ? '振动不可用' : 'Vibration unavailable'}</span>
        : <Button type="button" size="sm" className="h-7 px-2 text-xs" variant="outline"
          onClick={() => void vibrate(sample.slot)}>{zh ? '测试振动' : 'Test vibration'}</Button>}
    </div>
    <div className="break-words">{pressed.join('  ') || (zh ? '按下按键试试' : 'Press a button')}</div>
    <div className="flex flex-wrap justify-between gap-1 font-mono">
      <span>LT {lt}</span><span>RT {rt}</span>
      <span>L ({lx}, {ly})</span><span>R ({rx}, {ry})</span>
    </div>
  </div>;
}

function LocalChecks({ gamepad, mic, mac }: { gamepad: boolean; mic: boolean; mac: boolean }) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const t = (cn: string, en: string) => zh ? cn : en;
  const { device, start, stop, sample, vibrate, error, finished } = useNativeDeviceChecks();
  return <details className="text-xs" onToggle={event => { if (!event.currentTarget.open) stop(); }}>
    <summary className="cursor-pointer rounded-md px-2 py-2 hover:bg-foreground/5">{t('本机设备检测', 'Test local devices')}</summary>
    <div className="space-y-2 px-2 pb-2">
      <p className="text-muted-foreground">{t('每次检测 15 秒，不录音、不发送到远端。', '15 seconds per check. Nothing is recorded or sent to the host.')}</p>
      <div className="flex flex-wrap gap-2">
        {device ? <Button type="button" variant="outline" size="sm" onClick={stop}>{t('停止检测', 'Stop check')}</Button> : <>
          {gamepad && <Button type="button" variant="outline" size="sm" onClick={() => void start('gamepad')}>
            <Gamepad2 size={14} />{t('测试手柄', 'Test gamepad')}
          </Button>}
          {mic && <Button type="button" variant="outline" size="sm" onClick={() => void start('microphone')}>
            <Mic size={14} />{t('测试麦克风', 'Test mic')}
          </Button>}
        </>}
      </div>
      {device && !sample && <p role="status">{t('正在检测…', 'Checking…')}</p>}
      {sample && ('controllers' in sample
        ? sample.controllers.length
          ? sample.controllers.map(pad => <Controller key={pad.slot} sample={pad} zh={zh} vibrate={vibrate} />)
          : <p role="status">{mac
            ? t('连接手柄后，按一下手柄上的按键。', 'Connect a controller and press a button on it.')
            : t('未发现手柄，请连接支持 XInput 的手柄。', 'Connect an XInput controller to test it.')}</p>
        : <div className="space-y-1">
          <p className="break-words"><bdi>{sample.name || t('默认麦克风', 'Default microphone')}</bdi></p>
          <meter className="h-4 w-full" aria-label={t('输入电平', 'Input level')} min={0} max={100} value={sample.level} />
          <p className="text-muted-foreground">{t('说句话，看看电平是否变化。', 'Speak and watch the input level.')}</p>
        </div>)}
      {error ? <p role="alert" className="text-destructive">
        {error === 'mic-permission' ? t('请在「系统设置 → 隐私与安全性 → 麦克风」中允许 TernDock 访问。', 'Allow TernDock in System Settings → Privacy & Security → Microphone.')
          : error === 'microphone' && mac ? t('请在「系统设置 → 声音 → 输入」中选择可用的麦克风，然后重试。', 'Select a microphone in System Settings → Sound → Input, then try again.')
          : error === 'microphone' ? t('请检查默认麦克风和 Windows 麦克风权限。', 'Check the default microphone and Windows microphone access.')
          : error === 'gamepad' ? t('无法读取手柄，请检查连接并在当前窗口重试。', 'Check the controller connection, then try again in this window.')
          : error === 'vibration' ? t('无法振动，请重新连接手柄。', 'Vibration failed. Reconnect the controller.')
          : error === 'busy' ? t('上次检测正在结束，请稍后再试。', 'The last check is stopping. Try again in a moment.')
          : t('无法检测，请回到主窗口重试。', 'Return to the main window and try again.')}
      </p> : finished && <p role="status">{t('检测已结束。', 'Check ended.')}</p>}
    </div>
  </details>;
}

export function NativeDeviceChecks({ capabilities = [] }: { capabilities?: readonly string[] }) {
  const gamepad = capabilities.includes('gamepad');
  const mic = capabilities.includes('microphone');
  const platform = resolveSettingsPlatform();
  return (platform === 'win' || platform === 'mac') && (gamepad || mic)
    ? <LocalChecks key={String(gamepad) + String(mic)} gamepad={gamepad} mic={mic} mac={platform === 'mac'} />
    : null;
}
