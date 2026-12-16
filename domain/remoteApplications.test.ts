import test from 'node:test';
import assert from 'node:assert/strict';
import { applicationAction, applicationHost, applicationKey } from './remoteApplications';
import type { Host } from './models';

const host = {
  id: 'one',
  label: 'Work',
  hostname: 'remote',
  protocol: 'ssh',
  port: 22,
  sunshineConfig: { enabled: true, port: 47989, scaling: 'fit', openMode: 'tab' },
} as Host;
const app = { id: 12, name: 'Editor', kind: '', art_version: '' };

test('empty host launches, existing session resumes, conflicts require a choice', () => {
  const apps = [app];
  assert.equal(applicationAction({ apps, current: null }, app), 'launch');
  assert.equal(applicationAction({ apps, current: 12 }, app), 'resume');
  assert.equal(applicationAction({ apps, current: 9 }, app), 'conflict');
  assert.equal(applicationAction({ apps, current: 12 }, { ...app, name: 'Other' }), 'stale');
  assert.equal(applicationAction({ apps: [app, app], current: 12 }, app), 'stale');
});

test('per-app window preferences do not modify the saved desktop or another endpoint', () => {
  const opened = applicationHost(host, app, 'original');
  assert.equal(opened.protocol, 'sunshine');
  assert.equal(opened.sunshineConfig?.openMode, 'window');
  assert.equal(opened.sunshineConfig?.scaling, 'original');
  assert.equal(host.sunshineConfig?.scaling, 'fit');
  assert.equal(host.sunshineConfig?.openMode, 'tab');
  assert.equal(host.sunshineApp, undefined);
  assert.notEqual(applicationKey(host, app), applicationKey({ ...host, hostname: 'other' }, app));
  assert.notEqual(applicationKey(host, app), applicationKey(host, { ...app, id: 13 }));
});
