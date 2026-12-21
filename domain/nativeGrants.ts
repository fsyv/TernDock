import type { NativeDesktopGrant } from '@netcatty/plugin-contract';

export type ExtendedGrant = NonNullable<NativeDesktopGrant['extra']>;
export const streamDirections = ['toHost', 'toViewer'] as const;
export const exchanges = ['clipboard', 'images', 'files'] as const;
export const features = ['applications', 'virtualDisplays', 'privacy', 'microphone', 'curtain'] as const;

function record(raw: unknown): Record<string, unknown> {
  return raw && typeof raw === 'object' && !Array.isArray(raw) ? raw as Record<string, unknown> : {};
}

export function validExtra(raw: unknown): raw is ExtendedGrant {
  const input = record(raw);
  return features.every(key => typeof input[key] === 'boolean' || (key === 'curtain' && input[key] === undefined))
    && exchanges.every(key => streamDirections.every(dir => typeof record(input[key])[dir] === 'boolean'));
}

export function extraGrant(raw?: unknown, both = false): ExtendedGrant {
  const input = record(raw);
  const legacyText = both && !streamDirections.some(dir => record(input.clipboard)[dir] === true);
  const direction = (key: typeof exchanges[number]) => ({
    toHost: (key === 'clipboard' && legacyText) || record(input[key]).toHost === true,
    toViewer: (key === 'clipboard' && legacyText) || record(input[key]).toViewer === true,
  });
  return {
    clipboard: direction('clipboard'), images: direction('images'), files: direction('files'),
    microphone: input.microphone === true, applications: input.applications === true,
    curtain: input.curtain === true,
    virtualDisplays: input.virtualDisplays === true, privacy: input.privacy === true && input.virtualDisplays === true,
  };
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
    virtualDisplays: caps.includes('virtualDisplays'), privacy: caps.includes('privacy') && caps.includes('virtualDisplays'),
  };
}

export function supportsExtendedGrants(caps: readonly string[] | undefined) {
  return !!caps?.some(key => ['images', 'files', 'applications', 'microphone', 'virtualDisplays', 'privacy', 'curtain'].includes(key));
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
    clipboard: allowed.clipboard === true && selected.clipboard === true,
  };
  if (allowed.extra) {
    const maximum = extraGrant(allowed.extra, allowed.clipboard);
    const extra = limitExtra(maximum, extraGrant(selected.extra, selected.clipboard));
    if (!input) extra.curtain = false;
    grant.clipboard = extra.clipboard.toHost && extra.clipboard.toViewer;
    grant.extra = extra;
  }
  return grant;
}
