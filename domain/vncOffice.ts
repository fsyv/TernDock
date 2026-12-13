import type { Host } from './models';

// Separate vault records may describe the same computer. Never match by label,
// pass a VNC password to SSH, or use a temporary deep-link profile.
export function isOfficeSshTarget(hostname: string, target: Host) {
  return !!hostname && hostname === target.hostname && !target.ephemeral &&
    ['ssh', 'mosh', 'et'].includes(target.protocol ?? 'ssh');
}
