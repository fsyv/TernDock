import type { NativeDesktopGrant } from '@netcatty/plugin-contract';
import { isLanAddress } from './nativeDesktop';
import { isValidPort } from './protocols/builtins';
import { restrictGrant, validExtra } from './nativeGrants';
import {
  mergeTransfers, validTransferResult, validWorkspaceEvent, type HostApplications, type HostApplicationsRequest,
  type MicrophoneOutput, type Transfer, type TransferRequest, type TransferResult,
} from './nativeWorkspace';

export type HostGrant = NativeDesktopGrant;
export const viewOnly: HostGrant = { input: false, sound: false, clipboard: false, assistant: false, gamepad: false };
export const permissionKeys = ['input', 'sound', 'clipboard', 'assistant', 'gamepad'] as const;
export type AccessMode = 'once' | 'remember' | 'unattended';
export type NetworkCategory = 'private' | 'domain' | 'public' | null;
export function trustedProfile(category: NetworkCategory | undefined) {
  return category === 'private' || category === 'domain';
}

export interface HostDevice {
  peer_id: string;
  label: string;
  permissions: HostGrant;
  access: 'confirm_each_time' | 'unattended';
}

const auditActions = [
  'connected', 'disconnected', 'denied', 'paused', 'resumed', 'revoked',
  'restricted', 'assistant', 'microphone', 'application', 'display', 'transfer',
] as const;
export interface HostAuditEntry {
  at: number;
  action: typeof auditActions[number];
  result?: TransferResult;
  permissions?: HostGrant;
}

function validAudit(value: unknown): value is HostAuditEntry[] | undefined {
  return value === undefined || (Array.isArray(value) && value.length <= 32 && value.every(entry =>
    entry && Number.isSafeInteger(entry.at) && entry.at >= 0 && entry.at <= 253402300799
      && auditActions.includes(entry.action)
      && (entry.result === undefined || entry.action === 'transfer' && validTransferResult(entry.result))
      && (entry.permissions == null || validGrant(entry.permissions))));
}

export interface HostSnapshot {
  type: 'state';
  listening: boolean;
  restore?: boolean;
  discovery?: boolean;
  restorePending?: boolean;
  gamepadAvailable?: boolean;
  virtualDisplayStatus?: 'ready' | 'locked' | 'rdp' | 'unavailable' | null;
  canRequireConfirmation?: boolean;
  connected: boolean;
  paused?: boolean;
  addresses: string[];
  interfaceNames?: Record<string, string>;
  networkCategories?: Record<string, NetworkCategory>;
  address?: string | null;
  port: number;
  standby: 'notInstalled' | 'stopped' | 'starting' | 'waitingForLogin' | 'available' | null;
  standbyUpdate?: boolean;
  standbyOwned?: boolean | null;
  devices: HostDevice[];
  audit?: HostAuditEntry[];
}

export interface HostApproval {
  type: 'approval';
  unattendedAvailable?: boolean;
  identityChanged?: boolean;
  needsRepair?: boolean;
  peerId: string;
  address: string;
  known: boolean;
  label?: string | null;
  code: string;
  permissions: HostGrant;
}

export type HostSharing = { type: 'sharing'; peerId?: string | null; address: string; permissions: HostGrant; paused?: boolean; devices?: HostDevice[]; audit?: HostAuditEntry[] };
export type HostEvent = HostSnapshot | HostApproval | HostSharing | Transfer | HostApplications | MicrophoneOutput
  | { type: 'discovery'; enabled: boolean }
  | { type: 'pause'; paused: boolean }
  | { type: 'error'; message: string };

function validGrant(value: unknown): value is HostGrant {
  return !!value && typeof value === 'object'
    && ((value as HostGrant).extra == null || validExtra((value as HostGrant).extra))
    && permissionKeys.every(key => typeof (value as Partial<HostGrant>)[key] === 'boolean');
}

const validPeer = (value: unknown) => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
const validDevices = (devices: unknown): devices is HostDevice[] =>
  Array.isArray(devices) && devices.every(d => d && validPeer(d.peer_id)
    && typeof d.label === 'string' && validGrant(d.permissions)
    && (d.access === 'confirm_each_time' || d.access === 'unattended'));
const validAddress = (value: unknown) => typeof value === 'string' && isLanAddress(value);
function validInterfaceNames(names: unknown, addresses: string[]) {
  if (names === undefined) return true;
  if (!names || typeof names !== 'object' || Array.isArray(names)) return false;
  return Object.entries(names).every(([ip, label]) => addresses.includes(ip)
    && typeof label === 'string' && !!label.trim() && Array.from(label).length <= 64
    && !/[\p{Cc}\u202a-\u202e\u2066-\u2069]/u.test(label));
}
const standbyStates = new Set<HostSnapshot['standby']>(['notInstalled', 'stopped', 'starting', 'waitingForLogin', 'available', null]);

function validCategories(categories: unknown, addresses: string[]) {
  if (categories === undefined) return true;
  return !!categories && typeof categories === 'object' && !Array.isArray(categories)
    && Object.entries(categories).every(([ip, category]) => addresses.includes(ip)
      && (category === null || category === 'private' || category === 'domain' || category === 'public'));
}

// Events come from the extension process. An incomplete request, even one
// with a known label, must never expose an approval action.
export function validHostEvent(value: unknown): value is HostEvent {
  if (!value || typeof value !== 'object') return false;
  const event = value as HostEvent;
  switch (event.type) {
    case 'approval':
      return validPeer(event.peerId) && validAddress(event.address) && typeof event.known === 'boolean'
        && (event.unattendedAvailable === undefined || typeof event.unattendedAvailable === 'boolean')
        && (event.identityChanged === undefined || typeof event.identityChanged === 'boolean')
        && (event.needsRepair === undefined || typeof event.needsRepair === 'boolean')
        && typeof event.code === 'string' && /^\d{6}$/.test(event.code) && validGrant(event.permissions)
        && (event.label == null || typeof event.label === 'string');
    case 'state':
      return typeof event.listening === 'boolean' && typeof event.connected === 'boolean'
        && (event.discovery === undefined || typeof event.discovery === 'boolean')
        && (event.restore == null || typeof event.restore === 'boolean')
        && (event.restorePending == null || event.restorePending === false
          || (event.restorePending === true && event.restore === true && !event.listening && !event.connected))
        && (event.gamepadAvailable == null || typeof event.gamepadAvailable === 'boolean')
        && (event.virtualDisplayStatus == null || ['ready', 'locked', 'rdp', 'unavailable'].includes(event.virtualDisplayStatus))
        && (event.canRequireConfirmation === undefined || typeof event.canRequireConfirmation === 'boolean')
        && (event.standbyOwned == null || typeof event.standbyOwned === 'boolean')
        && (event.standbyUpdate === undefined || typeof event.standbyUpdate === 'boolean')
        && (event.paused == null || typeof event.paused === 'boolean') && standbyStates.has(event.standby)
        && Array.isArray(event.addresses) && event.addresses.every(validAddress)
        && validInterfaceNames(event.interfaceNames, event.addresses)
        && validCategories(event.networkCategories, event.addresses)
        && (event.address == null || validAddress(event.address)) && isValidPort(event.port)
        && validDevices(event.devices) && validAudit(event.audit);
    case 'sharing':
      return validAddress(event.address) && validGrant(event.permissions) && validAudit(event.audit)
        && (event.devices === undefined || validDevices(event.devices))
        && (event.peerId == null || validPeer(event.peerId)) && (event.paused == null || typeof event.paused === 'boolean');
    case 'pause':
      return typeof event.paused === 'boolean';
    case 'discovery':
      return typeof event.enabled === 'boolean';
    case 'applications':
    case 'micOutput':
    case 'transfer':
      return validWorkspaceEvent(event);
    case 'error':
      return typeof event.message === 'string';
    default:
      return false;
  }
}

export type HostCommand =
  | TransferRequest | HostApplicationsRequest
  | { type: 'micOutput'; endpoint: string }
  | { type: 'status' | 'stopSharing' | 'disconnect' | 'deny' }
  | { type: 'listen'; address: string; port: number; restore: boolean }
  | { type: 'pause'; paused: boolean }
  | { type: 'revoke'; peerId: string }
  | { type: 'standby'; enabled: boolean }
  | { type: 'discovery'; enabled: boolean }
  | { type: 'restrict'; peerId: string; permissions: HostGrant; requireConfirmation?: true }
  | { type: 'approve'; peerId: string; code: string; mode: AccessMode; label?: string; permissions: HostGrant };

export interface HostView {
  micOutput?: MicrophoneOutput;
  applications?: HostApplications;
  transfers?: Transfer[];
  discovery?: boolean;
  snapshot?: HostSnapshot;
  approval?: HostApproval;
  sharing?: HostSharing;
  paused?: boolean;
  error?: string;
  peerCancelled?: boolean;
}

export function hostEvent(state: HostView, event: HostEvent): HostView {
  switch (event.type) {
    case 'state':
      return {
        snapshot: event, error: state.error, paused: event.paused ?? false,
        discovery: event.discovery ?? (event.listening ? state.discovery : false),
        applications: state.applications,
        micOutput: state.micOutput,
        transfers: event.connected ? state.transfers : undefined,
        sharing: event.connected ? state.sharing : undefined,
        peerCancelled: state.peerCancelled && event.listening && !event.connected,
      };
    case 'error':
      // Host 0.2.x uses this exact local message for a viewer cancelling
      // the code check. Keep actual connection failures visible.
      if (state.snapshot?.listening && !state.snapshot.connected && !state.sharing
        && event.message === '对方未允许连接') {
        return { ...state, approval: undefined, error: undefined, peerCancelled: true };
      }
      return { ...state, approval: undefined, error: event.message, peerCancelled: false };
    case 'approval':
      return { ...state, approval: event, error: undefined, peerCancelled: false };
    case 'sharing':
      return {
        ...state, approval: undefined, sharing: event, paused: event.paused ?? false, error: undefined, peerCancelled: false,
        transfers: state.sharing?.peerId === event.peerId && state.sharing?.address === event.address ? state.transfers : undefined,
        snapshot: state.snapshot && {
          ...state.snapshot, connected: true, paused: event.paused ?? false,
          devices: event.devices ?? state.snapshot.devices,
          audit: event.audit ?? state.snapshot.audit,
        },
      };
    case 'pause':
      return { ...state, paused: event.paused };
    case 'discovery':
      return { ...state, discovery: event.enabled };
    case 'applications':
      return { ...state, applications: event };
    case 'micOutput':
      return { ...state, micOutput: event };
    case 'transfer':
      return state.sharing ? { ...state, transfers: mergeTransfers(state.transfers, event) } : state;
    default:
      return state;
  }
}

// Send only grants explicitly selected for this particular request. A remembered
// device's existing policy cannot be upgraded by an incoming approval.
export function approveHost(
  request: HostApproval, chosen: HostGrant, mode: AccessMode, label: string,
): Extract<HostCommand, { type: 'approve' }> {
  const permissions = restrictGrant(request.permissions, chosen);
  const access = request.known || (mode === 'unattended' && !request.unattendedAvailable) ? 'once' : mode;
  return {
    type: 'approve', peerId: request.peerId, code: request.code, permissions,
    mode: access,
    ...(access !== 'once' && label.trim() ? { label: label.trim() } : {}),
  };
}
