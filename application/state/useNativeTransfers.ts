import { useLayoutEffect, useRef, useState } from 'react';
import type { HostGrant } from '../../domain/nativeHost';
import { canTransfer, type Transfer, type TransferAction, type TransferRequest } from '../../domain/nativeWorkspace';
import { NativeDropError, stageNativeDrop, type DropPhase } from '../../infrastructure/services/nativeDrop';
import { netcattyBridge } from '../../infrastructure/services/netcattyBridge';
import { isMacPlatform } from '../../lib/utils';

export type TransferIssue = NativeDropError['code'] | 'request' | 'tooMany' | 'drop' | 'focus' | 'busy' | 'staging'
  | 'clipboardChanged' | 'clipboardFiles' | 'clipboardMany' | 'clipboardPrivate' | 'dropRead';
type Task = { phase: DropPhase | 'request'; progress: number };
type Options = {
  scope?: string;
  pasteStamp?: string;
  host?: boolean;
  disabled?: boolean;
  grant?: HostGrant;
  transfers?: readonly Transfer[];
  onRequest: (command: TransferRequest) => Promise<void>;
};

// The session owns file preparation. Closing the popover must neither cancel it
// nor allow a second drop to replace the first one.
export function useNativeTransferControls({ scope, pasteStamp, host = false, disabled, grant, transfers, onRequest }: Options) {
  const [task, setTask] = useState<Task>();
  const [error, setError] = useState<TransferIssue>();
  const active = useRef<AbortController | undefined>(undefined);
  const clipboardStamp = useRef(pasteStamp);
  const sendFiles = !!grant && canTransfer(grant, host, false, 'file');
  const sending = !!transfers?.some(item => !item.incoming &&
    ['preparing', 'offered', 'sending', 'paused', 'resuming'].includes(item.state));
  const canDrop = sendFiles && !disabled && !task && !sending;
  useLayoutEffect(() => {
    setTask(undefined);
    setError(undefined);
    return () => {
      active.current?.abort();
      active.current = undefined;
    };
  }, [scope]);
  useLayoutEffect(() => {
    clipboardStamp.current = pasteStamp;
    setError(current => current?.startsWith('clipboard') ? undefined : current);
  }, [pasteStamp]);
  useLayoutEffect(() => {
    if (!sendFiles || disabled) active.current?.abort();
  }, [sendFiles, disabled]);

  async function run(input: TransferRequest | DataTransfer, trustedDrop = false) {
    const command = 'action' in input;
    if (disabled || active.current || (!command && !canDrop)) return;
    const controller = new AbortController();
    active.current = controller;
    setError(undefined);
    setTask({ phase: command ? 'request' : 'collect', progress: 0 });
    try {
      if (command) {
        await onRequest(input);
      } else {
        const update = (change: Partial<Task>) => {
          if (active.current === controller && !controller.signal.aborted) {
            setTask(current => current && { ...current, ...change });
          }
        };
        let percent = 0;
        // Finder can deliver a drop while it still owns keyboard focus.
        // Capture WebKit's transient entries in this event, but wait for the
        // destination window before asking its native dialog to confirm.
        const focus = trustedDrop && isMacPlatform() && document.visibilityState === 'visible' && !document.hasFocus()
          ? netcattyBridge.get()?.windowFocus?.().catch(() => false) : undefined;
        await stageNativeDrop(input, async cmd => {
          if (cmd.action === 'dropBegin' && focus) {
            const focused = await focus;
            controller.signal.throwIfAborted();
            if (!focused && !document.hasFocus()) throw new Error('请先激活当前连接窗口');
          }
          await onRequest(cmd);
        }, controller.signal, fraction => {
          const next = Math.floor(fraction * 100);
          if (next === percent) return;
          percent = next;
          update({ progress: next });
        }, phase => update({ phase }));
      }
    } catch (cause) {
      // A delayed rejection from an older Cmd+V cannot invalidate the fresh
      // confirmation currently on screen.
      if (command && (input.action === 'sendClipboardFiles' || input.action === 'sendImage')
        && clipboardStamp.current !== pasteStamp) return;
      const reason = cause instanceof Error ? cause.message : String(cause);
      if (active.current === controller && !controller.signal.aborted && reason !== '已取消发送') {
        setError(cause instanceof NativeDropError ? cause.code
          : reason.includes('剪贴板已变化') ? 'clipboardChanged'
          : reason.includes('剪贴板文件过多') ? 'clipboardMany'
          : reason.includes('未能读取剪贴板文件') ? 'clipboardFiles'
          : reason.includes('剪贴板内容已标记为私密') ? 'clipboardPrivate'
          : reason.includes('无法准备拖入的文件') ? 'dropInvalid'
          : !command && cause instanceof DOMException &&
            ['NotFoundError', 'NotReadableError', 'SecurityError', 'NotAllowedError'].includes(cause.name) ? 'dropRead'
          : reason.includes('2048 项') ? 'tooMany'
          : reason.includes('已有文件正在') ? 'busy'
          : reason.includes('无法暂存文件') ? 'staging'
          : reason.includes('激活当前连接窗口') || reason.includes('当前窗口中拖入') ? 'focus'
          : command ? 'request' : 'drop');
      }
    } finally {
      if (active.current === controller) {
        active.current = undefined;
        setTask(undefined);
      }
    }
  }
  return {
    task, error, sending, canDrop, boundPaste: pasteStamp != null,
    drop: (data: DataTransfer, trustedDrop = false) => run(data, trustedDrop),
    request: (action: TransferAction, id?: number) => {
      const clipboard = action === 'sendClipboardFiles' || action === 'sendImage';
      return run({ type: 'transfer', action, id, ...(clipboard && pasteStamp != null ? { pasteStamp } : {}) });
    },
    cancel: () => active.current?.abort(),
  };
}

export type NativeTransferControls = ReturnType<typeof useNativeTransferControls>;
