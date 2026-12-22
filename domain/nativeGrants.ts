import type { NativeDesktopGrant } from '@netcatty/plugin-contract';

export type ExtendedGrant = NonNullable<NativeDesktopGrant['extra']>;
export const permissionKeys = ['input', 'sound', 'assistant', 'gamepad'] as const;
export const streamDirections = ['toHost', 'toViewer'] as const;
export const exchanges = ['clipboard', 'images', 'files'] as const;
export const features = ['applications', 'virtualDisplays', 'privacy', 'microphone', 'curtain', 'power'] as const;

function record(raw: unknown): Record<string, unknown> {
  return raw && typeof raw === 'object' && !Array.isArray(raw) ? raw as Record<string, unknown> : {};
}

export function validExtra(raw: unknown): raw is ExtendedGrant {
  const input = record(raw);
  return Object.keys(input).length === features.length + exchanges.length
    && features.every(key => typeof input[key] === 'boolean')
    && exchanges.every(key => {
      const direction = record(input[key]);
      return Object.keys(direction).length === streamDirections.length
        && streamDirections.every(dir => typeof direction[dir] === 'boolean');
    });
}

export function validGrant(value: unknown): value is NativeDesktopGrant {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
  const grant = value as Partial<NativeDesktopGrant>;
  return Object.keys(grant).every(key => key === 'extra' || permissionKeys.some(k => k === key))
    && permissionKeys.every(key => typeof grant[key] === 'boolean')
    && (grant.extra === undefined || validExtra(grant.extra))
    && (grant.input || !(grant.assistant || grant.gamepad || grant.extra?.power || grant.extra?.curtain));
}

export function extraGrant(raw?: unknown): ExtendedGrant {
  const input = record(raw);
  const direction = (key: typeof exchanges[number]) => ({
    toHost: record(input[key]).toHost === true,
    toViewer: record(input[key]).toViewer === true,
  });
  return {
    clipboard: direction('clipboard'), images: direction('images'), files: direction('files'),
    microphone: input.microphone === true, applications: input.applications === true,
    curtain: input.curtain === true,
    power: input.power === true,
    virtualDisplays: input.virtualDisplays === true, privacy: input.privacy === true && input.virtualDisplays === true,
  };
}

/** Live sync needs the same direction in both the local settings and the session grant. */
export function clipboardSyncDirections(selected?: ExtendedGrant | null, granted?: ExtendedGrant | null) {
  const toHost = selected?.clipboard.toHost === true && granted?.clipboard.toHost === true;
  const toViewer = selected?.clipboard.toViewer === true && granted?.clipboard.toViewer === true;
  return toHost || toViewer ? { toHost, toViewer } : undefined;
}

export function hasExtra(raw?: ExtendedGrant | null) {
  return !!raw && (features.some(key => raw[key]) || exchanges.some(key => streamDirections.some(dir => raw[key][dir])));
}

export function manifestExtra(caps: readonly string[]): ExtendedGrant {
  const direction = (key: string) => ({ toHost: caps.includes(key), toViewer: caps.includes(key) });
  return {
    clipboard: direction('clipboard'), images: direction('images'), files: direction('files'),
    microphone: caps.includes('microphone'), applications: caps.includes('applications'),
    curtain: caps.includes('curtain'),
    power: caps.includes('power'),
    virtualDisplays: caps.includes('virtualDisplays'), privacy: caps.includes('privacy') && caps.includes('virtualDisplays'),
  };
}

/** Saving unchanged permissions must not disconnect an active desktop. */
export function removesAccess(current: NativeDesktopGrant, next: NativeDesktopGrant) {
  const { extra } = current;
  return permissionKeys.some(key => current[key] && !next[key])
    || !!extra && (features.some(key => extra[key] && !next.extra?.[key])
      || exchanges.some(key => streamDirections.some(dir => extra[key][dir] && !next.extra?.[key][dir])));
}

export function limitExtra(maximum: ExtendedGrant, requested: ExtendedGrant): ExtendedGrant {
  const extra = extraGrant(requested);
  for (const key of features) extra[key] = extra[key] === true && maximum[key] === true;
  for (const key of exchanges) for (const dir of streamDirections) {
    extra[key][dir] = extra[key][dir] && maximum[key][dir];
  }
  return extra;
}

/** Pairing, reconnect and restriction all narrow the same offer without adding rights. */
export function restrictGrant(allowed: NativeDesktopGrant, selected: NativeDesktopGrant): NativeDesktopGrant {
  const input = allowed.input === true && selected.input === true;
  const grant: NativeDesktopGrant = {
    input, assistant: input && allowed.assistant === true && selected.assistant === true,
    gamepad: input && allowed.gamepad === true && selected.gamepad === true,
    sound: allowed.sound === true && selected.sound === true,
  };
  if (allowed.extra && selected.extra) {
    const extra = limitExtra(allowed.extra, selected.extra);
    if (!input) { extra.curtain = false; extra.power = false; }
    if (hasExtra(extra)) grant.extra = extra;
  }
  return grant;
}
