import type { NativeDesktopGrant } from '@netcatty/plugin-contract';
import { validPowerEvent, type PowerEvent } from './nativePower';
import { isLanAddress } from './nativeDesktop';
import { isValidPort } from './protocols/builtins';
import { restrictGrant, validGrant } from './nativeGrants';
import {
  mergeTransfers, validTransferResult, validWorkspaceEvent, type HostApplications, type HostApplicationsRequest,
  type MicrophoneOutput, type Transfer, type TransferRequest, type TransferResult,
} from './nativeWorkspace';

export type HostGrant = NativeDesktopGrant;
export const viewOnly: HostGrant = { input: false, sound: false, assistant: false, gamepad: false };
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
  'restricted', 'sleep', 'restart', 'shutdown', 'powerCancelled', 'assistant', 'microphone', 'application', 'display', 'transfer',
] as const;
export interface HostAuditEntry {
  at: number;
  action: typeof auditActions[number];
  reason?: 'timeout' | 'cancelled';
  result?: TransferResult;
  permissions?: HostGrant;
}

function validAudit(value: unknown): value is HostAuditEntry[] | undefined {
  return value === undefined || (Array.isArray(value) && value.length <= 32 && value.every(entry =>
    entry && Number.isSafeInteger(entry.at) && entry.at >= 0 && entry.at <= 253402300799
      && auditActions.includes(entry.action)
      && (entry.reason === undefined || entry.action === 'denied' && (entry.reason === 'timeout' || entry.reason === 'cancelled'))
      && (entry.result === undefined || entry.action === 'transfer' && validTransferResult(entry.result))
      && (entry.permissions == null || validGrant(entry.permissions))));
}

export interface HostAccessPolicy {
  revision: number;
  configured: boolean;
  remember: boolean;
  permissions: HostGrant;
}

export interface HostDisplay {
  id: string;
  name: string;
  width: number;
  height: number;
  primary: boolean;
}

function validHostDisplays(event: HostSnapshot): boolean {
  if (event.displays === undefined) return event.displayId == null;
  const ids = new Set<string>();
  if (!Array.isArray(event.displays) || event.displays.length > 32) return false;
  for (const screen of event.displays) {
    if (!screen || typeof screen.id !== 'string' || ids.has(screen.id)
      || !/^[a-f\d]{8}(?:-[a-f\d]{4}){3}-[a-f\d]{12}$/i.test(screen.id)
      || typeof screen.name !== 'string' || !screen.name.trim() || screen.name.length > 160
      || typeof screen.primary !== 'boolean' || !Number.isSafeInteger(screen.width) || screen.width <= 0
      || !Number.isSafeInteger(screen.height) || screen.height <= 0) return false;
    ids.add(screen.id);
  }
  return event.virtualScreen || !event.listening ? event.displayId == null
    : typeof event.displayId === 'string' && ids.has(event.displayId);
}

export interface HostSnapshot {
  accessPolicy?: HostAccessPolicy;
  type: 'state';
  listening: boolean;
  restore?: boolean;
  startAtLogin?: boolean;
  virtualScreen?: boolean;
  displays?: HostDisplay[];
  displayId?: string | null;
  localStop?: boolean;
  networkInterrupted?: boolean;
  networkConflict?: boolean;
  networkWatchUnavailable?: boolean;
  networkGeneration?: string;
  retryAddress?: string | null;
  shareWindows?: boolean;
  allowTrustedDevices?: boolean;
  inputAvailable?: boolean;
  screenRecordingGranted?: boolean;
  discovery?: boolean;
  restorePending?: boolean;
  restoreFailed?: boolean;
  restoreReason?: 'checking' | 'login' | 'network' | 'service' | 'port' | 'retry' | null;
  gamepadAvailable?: boolean;
  virtualDisplayStatus?: 'ready' | 'locked' | 'rdp' | 'unavailable' | null;
  connected: boolean;
  paused?: boolean;
  addresses: string[];
  automaticAddresses?: string[];
  listeningAddresses?: string[];
  deviceName?: string | null;
  discoveryId?: string | null;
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
  remainingMs?: number;
  hostDecides?: boolean;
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
export type HostEvent = PowerEvent | HostSnapshot | HostApproval | HostSharing | Transfer | HostApplications | MicrophoneOutput
  | { type: 'discovery'; enabled: boolean; discoveryId?: string | null }
  | { type: 'openSettings' }
  | { type: 'pause'; paused: boolean }
  | { type: 'error'; message: string; code?: string };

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
    case 'power': return validPowerEvent(event);
    case 'openSettings': return true;
    case 'approval':
      return (event.remainingMs === undefined || (typeof event.remainingMs === 'number'
          && Number.isInteger(event.remainingMs) && event.remainingMs >= 0 && event.remainingMs <= 88_000))
        && validPeer(event.peerId) && validAddress(event.address) && typeof event.known === 'boolean'
        && (event.unattendedAvailable === undefined || typeof event.unattendedAvailable === 'boolean')
        && (event.identityChanged === undefined || typeof event.identityChanged === 'boolean')
        && (event.needsRepair === undefined || typeof event.needsRepair === 'boolean')
        && typeof event.code === 'string' && /^\d{6}$/.test(event.code) && validGrant(event.permissions)
        && (event.label == null || typeof event.label === 'string');
    case 'state':
      return typeof event.listening === 'boolean' && typeof event.connected === 'boolean'
        && (event.accessPolicy === undefined || (!!event.accessPolicy
          && Number.isSafeInteger(event.accessPolicy.revision) && event.accessPolicy.revision >= 0
          && typeof event.accessPolicy.configured === 'boolean' && typeof event.accessPolicy.remember === 'boolean'
          && validGrant(event.accessPolicy.permissions)))
        && (event.discovery === undefined || typeof event.discovery === 'boolean')
        && (event.restore == null || typeof event.restore === 'boolean')
        && validHostDisplays(event)
        && (event.localStop === undefined || typeof event.localStop === 'boolean')
        && (event.shareWindows === undefined || typeof event.shareWindows === 'boolean')
        && (event.virtualScreen === undefined || typeof event.virtualScreen === 'boolean')
        && (event.allowTrustedDevices === undefined || typeof event.allowTrustedDevices === 'boolean')
        && (event.screenRecordingGranted === undefined || typeof event.screenRecordingGranted === 'boolean')
        && (event.inputAvailable === undefined || typeof event.inputAvailable === 'boolean')
        && (event.startAtLogin === undefined || typeof event.startAtLogin === 'boolean')
        && (event.restoreFailed === undefined || event.restoreFailed === false
          || (event.restoreFailed === true && !event.restore && !event.restorePending && !event.listening && !event.connected))
        && (event.restoreReason == null || (event.restorePending === true
          && ['checking', 'login', 'network', 'service', 'port', 'retry'].includes(event.restoreReason)))
        && (event.restorePending == null || event.restorePending === false
          || (event.restorePending === true && event.restore === true && !event.listening && !event.connected))
        && (event.gamepadAvailable == null || typeof event.gamepadAvailable === 'boolean')
        && (event.virtualDisplayStatus == null || ['ready', 'locked', 'rdp', 'unavailable'].includes(event.virtualDisplayStatus))
        && (event.standbyOwned == null || typeof event.standbyOwned === 'boolean')
        && (event.standbyUpdate === undefined || typeof event.standbyUpdate === 'boolean')
        && (event.paused == null || typeof event.paused === 'boolean') && standbyStates.has(event.standby)
        && Array.isArray(event.addresses) && event.addresses.every(validAddress)
        && (event.networkGeneration === undefined || (typeof event.networkGeneration === 'string'
          && /^[a-f\d]{8}(?:-[a-f\d]{4}){3}-[a-f\d]{12}$/i.test(event.networkGeneration)))
        && (event.networkWatchUnavailable === undefined || event.networkWatchUnavailable === false ||
          (event.networkWatchUnavailable === true && !event.listening && !event.connected && event.addresses.length === 0))
        && (event.networkConflict === undefined || event.networkConflict === false ||
          (event.networkConflict === true && !event.listening && !event.connected && event.addresses.length === 0))
        && (event.networkInterrupted === undefined || event.networkInterrupted === false ||
          (event.networkInterrupted === true && !event.listening && !event.connected && !event.allowTrustedDevices &&
            !event.discovery && !event.shareWindows && !event.restorePending))
        && (event.retryAddress == null || (event.networkInterrupted === true && event.addresses.includes(event.retryAddress)))
        && [event.automaticAddresses, event.listeningAddresses].every(list => list === undefined ||
          (Array.isArray(list) && list.every(ip => event.addresses.includes(ip)) && new Set(list).size === list.length))
        && (event.deviceName == null || (typeof event.deviceName === 'string' && /^[\p{L}\p{N}_-]{1,60}$/u.test(event.deviceName)))
        && (event.discoveryId == null || (typeof event.discoveryId === 'string' && /^[A-F0-9]{12}$/.test(event.discoveryId)))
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
      return typeof event.enabled === 'boolean' && (event.discoveryId == null ||
        (typeof event.discoveryId === 'string' && /^[A-F0-9]{12}$/.test(event.discoveryId)));
    case 'applications':
    case 'micOutput':
    case 'transfer':
      return validWorkspaceEvent(event);
    case 'error':
      return typeof event.message === 'string' && (event.code === undefined || typeof event.code === 'string');
    default:
      return false;
  }
}

export type HostCommand =
  | { type: 'accessPolicy'; revision: number; enabled: boolean; remember: boolean; password?: string; permissions: HostGrant }
  | { type: 'deviceAccess'; revision: number; peerId: string; permissions: HostGrant; access: HostDevice['access'] }
  | { type: 'power'; action: 'cancel'; requestId: number }
  | TransferRequest | HostApplicationsRequest
  | { type: 'micOutput'; endpoint: string }
  | { type: 'status' | 'requestInputAccess' | 'stopSharing' | 'disconnect' | 'deny' }
  | { type: 'listen'; address: string; port: number; restore: boolean; shareWindows?: true; virtualScreen?: true; displayId?: string; allowTrustedDevices?: true; startAtLogin?: true; automaticAddresses?: string[]; networkGeneration?: string }
  | { type: 'pause'; paused: boolean }
  | { type: 'revoke'; peerId: string }
  | { type: 'standby'; enabled: boolean }
  | { type: 'discovery'; enabled: boolean }
  | { type: 'restrict'; peerId: string; permissions: HostGrant; requireConfirmation?: true }
  | { type: 'approve'; peerId: string; code: string; mode: AccessMode; label?: string; permissions: HostGrant };

export interface HostView {
  power?: PowerEvent;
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
        power: event.connected && !event.paused ? state.power : undefined,
        transfers: event.connected ? state.transfers : undefined,
        sharing: event.connected ? state.sharing : undefined,
        peerCancelled: state.peerCancelled && event.listening && !event.connected,
      };
    case 'error':
      if (event.code === 'hostExited') return { error: event.message };
      if (event.code === 'peerCancelled' && state.snapshot?.listening && !state.snapshot.connected && !state.sharing) {
        return { ...state, approval: undefined, error: undefined, peerCancelled: true };
      }
      return { ...state, approval: undefined, error: event.message, peerCancelled: false };
    case 'approval':
      return { ...state, approval: event, error: undefined, peerCancelled: false };
    case 'sharing':
      return {
        ...state, approval: undefined, sharing: event, paused: event.paused ?? false, error: undefined, peerCancelled: false,
        power: !event.paused && state.sharing?.peerId === event.peerId && state.sharing?.address === event.address ? state.power : undefined,
        transfers: state.sharing?.peerId === event.peerId && state.sharing?.address === event.address ? state.transfers : undefined,
        snapshot: state.snapshot && {
          ...state.snapshot, connected: true, paused: event.paused ?? false,
          devices: event.devices ?? state.snapshot.devices,
          audit: event.audit ?? state.snapshot.audit,
        },
      };
    case 'power':
      if (!state.sharing?.permissions.input || !state.sharing.permissions.extra?.power || state.paused ||
          (event.state !== 'pending' && state.power?.requestId !== event.requestId)) return state;
      return { ...state, power: event.state === 'pending' ? event : undefined,
        error: event.state === 'failed' ? event.error : state.error };
    case 'pause':
      return { ...state, power: undefined, paused: event.paused };
    case 'discovery':
      return { ...state, discovery: event.enabled, snapshot: state.snapshot && {
        ...state.snapshot, discovery: event.enabled,
        discoveryId: event.enabled ? (event.discoveryId === undefined ? state.snapshot.discoveryId : event.discoveryId) : null,
      } };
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
