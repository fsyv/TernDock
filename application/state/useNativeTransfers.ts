import { useLayoutEffect, useRef, useState } from 'react';
import type { HostGrant } from '../../domain/nativeHost';
import { canTransfer, type Transfer, type TransferAction, type TransferRequest } from '../../domain/nativeWorkspace';
import { NativeDropError, stageNativeDrop, type DropPhase } from '../../infrastructure/services/nativeDrop';

export type TransferIssue = NativeDropError['code'] | 'request' | 'tooMany' | 'drop' | 'focus' | 'busy';
type Task = { phase: DropPhase | 'request'; progress: number };
type Options = {
  scope?: string;
  host?: boolean;
  disabled?: boolean;
  grant?: HostGrant;
  transfers?: readonly Transfer[];
  onRequest: (command: TransferRequest) => Promise<void>;
};

// The session owns file preparation. Closing the popover must neither cancel it
// nor allow a second drop to replace the first one.
export function useNativeTransferControls({ scope, host = false, disabled, grant, transfers, onRequest }: Options) {
  const [task, setTask] = useState<Task>();
  const [error, setError] = useState<TransferIssue>();
  const active = useRef<AbortController | undefined>(undefined);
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
    if (!sendFiles || disabled) active.current?.abort();
  }, [sendFiles, disabled]);

  async function run(input: TransferRequest | DataTransfer) {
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
        await stageNativeDrop(input, onRequest, controller.signal, fraction => {
          const next = Math.floor(fraction * 100);
          if (next === percent) return;
          percent = next;
          update({ progress: next });
        }, phase => update({ phase }));
      }
    } catch (cause) {
      const reason = cause instanceof Error ? cause.message : String(cause);
      if (active.current === controller && !controller.signal.aborted && reason !== '已取消发送') {
        setError(cause instanceof NativeDropError ? cause.code
          : reason.includes('2048 项') ? 'tooMany'
          : reason.includes('已有文件正在') ? 'busy'
          : !command && (reason.includes('激活当前连接窗口') || reason.includes('当前窗口中拖入')) ? 'focus'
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
    task, error, sending, canDrop,
    drop: (data: DataTransfer) => run(data),
    request: (action: TransferAction, id?: number) => run({ type: 'transfer', action, id }),
    cancel: () => active.current?.abort(),
  };
}

export type NativeTransferControls = ReturnType<typeof useNativeTransferControls>;
