import { useState } from 'react';
import { hasExtra, permissionKeys } from '../../../domain/nativeGrants';
import { useApprovalSeconds } from '../../host/useApprovalSeconds';
import { ShieldCheck } from 'lucide-react';
import { useI18n } from '../../../application/i18n/I18nProvider';
import {
  approveHost, viewOnly, type AccessMode, type HostApproval,
  type HostCommand, type HostGrant,
} from '../../../domain/nativeHost';
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '../../ui/dialog';
import { Button } from '../../ui/button';
import { Input } from '../../ui/input';
import { NativeDesktopAccess } from '../../host/NativeDesktopAccess';

export function HostApprovalDialog({ request, name, send, busy, error, unattendedHint, remainingMs }: {
  remainingMs?: number;
  request: HostApproval;
  name: string;
  send: (command: HostCommand) => void;
  busy: boolean;
  error?: string;
  unattendedHint?: string;
}) {
  const zh = useI18n().resolvedLocale.startsWith('zh');
  const [mode, setMode] = useState<AccessMode>('once');
  const [label, setLabel] = useState('');
  const local = request.address === '127.0.0.1';
  const alias = request.known && request.label && request.label !== request.address ? request.label : undefined;
  const [grant, setGrant] = useState<HostGrant>(request.hostDecides && request.known ? request.permissions : viewOnly);
  const remaining = useApprovalSeconds(remainingMs);
  const pictureOnly = !permissionKeys.some(key => grant[key]) && !hasExtra(grant.extra);
  const deny = () => { if (!busy) send({ type: 'deny' }); };
  return <Dialog open onOpenChange={open => { if (!open) deny(); }}>
    <DialogContent data-host-security-surface="" className="flex max-h-[94dvh] min-h-0 flex-col gap-3 overflow-hidden p-4 sm:p-5">
      <DialogHeader className="shrink-0">
        <DialogTitle className="flex items-center gap-2 pr-8">
          <ShieldCheck size={18} className="shrink-0 text-primary" />
          {zh ? '允许连接这台电脑？' : 'Allow access to this computer?'}
          <bdi className="ml-auto max-w-[35%] truncate text-xs font-normal text-muted-foreground" title={name}>{name}</bdi>
        </DialogTitle>
      </DialogHeader>
      <div className="min-h-0 space-y-3 overflow-y-auto overscroll-contain px-1 pb-1">
      {(request.identityChanged || request.needsRepair) && (
        <p role="alert" className="text-sm text-destructive">
          {zh ? '设备身份或授权记录已变更，请先核对请求方。' : 'The device identity or authorization changed. Verify the requester first.'}
        </p>
      )}
      <p className="break-words text-sm">
        {zh ? '连接请求来自 ' : 'Request from '}
        <bdi className="font-medium" title={local ? undefined : request.address}>
          {local ? (zh ? '本机' : 'This PC') : alias || request.address}
        </bdi>
        {local && alias && <> · <bdi>{alias}</bdi></>}
      </p>
      <div className="rounded-lg bg-muted p-3 text-center">
        <div dir="ltr" className="font-mono text-3xl tracking-[0.24em] tabular-nums">{request.code}</div>
        <p className="mt-1 text-xs text-muted-foreground">{local
          ? (zh ? '请核对本机两个窗口的验证码。若非本人操作，请拒绝。' : 'Check both windows on this computer. Deny unexpected requests.')
          : (zh ? '仅在认识对方且验证码一致时允许连接。' : 'Allow only if you recognize the device and both codes match.')}</p>
      </div>
      <NativeDesktopAccess host known={request.known} disabled={busy} allowed={request.permissions}
        unattendedAvailable={request.unattendedAvailable} unattendedHint={unattendedHint}
        permissions={grant} setPermissions={setGrant} mode={mode} setMode={setMode} />
      {!request.known && mode !== 'once' && <Input aria-label={zh ? '设备名称' : 'Device name'} value={label}
        maxLength={64} disabled={busy} placeholder={zh ? '设备名称（可选）' : 'Device name (optional)'}
        onChange={event => setLabel(event.target.value)} />}
      {error && <p role="alert" className="text-xs text-destructive">{error}</p>}
      </div>
      <DialogFooter className="shrink-0 flex-row flex-wrap items-center justify-end gap-2 border-t pt-3 sm:space-x-0">
        <span role="timer" className="mr-auto text-xs tabular-nums text-muted-foreground">{zh ? "剩余 " : ""}{remaining}{zh ? " 秒" : "s left"}</span>
        <Button variant="outline" disabled={busy} onClick={deny}>{zh ? '拒绝' : 'Deny'}</Button>
        <Button variant={mode === 'unattended' ? 'destructive' : 'default'} disabled={busy || remaining === 0}
          onClick={() => send(approveHost(request, grant, mode, label))}>
          {mode === 'unattended' ? (zh ? '允许无人值守' : 'Allow unattended access')
            : pictureOnly ? (zh ? '验证码一致，仅允许观看' : 'Allow viewing only')
            : (zh ? '验证码一致，允许所选权限' : 'Allow selected access')}
        </Button>
      </DialogFooter>
    </DialogContent>
  </Dialog>;
}
