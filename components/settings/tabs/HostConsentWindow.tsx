import { useEffect, useRef, useState } from 'react';
import { useI18n } from '../../../application/i18n/I18nProvider';
import { validHostEvent, type HostApproval, type HostCommand } from '../../../domain/nativeHost';
import { reviewHostOffer } from '../../../infrastructure/services/nativeHost';
import { HostApprovalDialog } from './HostApprovalDialog';

export default function HostConsentWindow() {
  const [request, setRequest] = useState<{ event: HostApproval; remainingMs: number }>();
  const [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const submitted = useRef(false);
  const zh = useI18n().resolvedLocale.startsWith('zh');
  useEffect(() => {
    let active = true;
    void reviewHostOffer({ type: 'review' }).then(result => {
      if (!active) return;
      const { event, remainingMs } = result as {event: unknown; remainingMs: number};
      if (!validHostEvent(event) || event.type !== 'approval' ||
          !Number.isFinite(remainingMs) || remainingMs <= 0 || remainingMs > 88_000) {
        throw new Error('Invalid request');
      }
      setRequest({ event, remainingMs });
    }).catch(() => {
      if (!active) return;
      setFailed(true);
      void reviewHostOffer({ type: 'deny' }).catch(() => {});
    });
    return () => { active = false; };
  }, []);
  const decide = (command: HostCommand) => {
    if (submitted.current || (command.type !== 'approve' && command.type !== 'deny')) return;
    submitted.current = true;
    setBusy(true);
    void reviewHostOffer(command).catch(() => {
      setFailed(true);
      void reviewHostOffer({ type: 'deny' }).catch(() => {});
    });
  };
  if (failed) return <p className="p-6" role="alert">{zh ? '此请求已失效，请让对方重新连接。' : 'Request expired. Ask the other device to reconnect.'}</p>;
  if (!request) return null;
  return <HostApprovalDialog name="TD Host" request={request.event} remainingMs={request.remainingMs}
    send={decide} busy={busy} />;
}
