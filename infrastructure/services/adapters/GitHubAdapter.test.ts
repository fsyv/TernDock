import assert from 'node:assert/strict';
import test from 'node:test';

import { GitHubAdapter, deleteSyncGist, downloadGistRevision, downloadSyncGist, getUserInfo, pollForToken } from './GitHubAdapter.ts';
import { SYNC_CONSTANTS } from '../../../domain/sync.ts';
import { netcattyBridge } from '../netcattyBridge.ts';

test('device-flow expiry and rotating refresh credentials survive concurrent Gist reads', async t => {
  let calls = 0;
  t.mock.method(netcattyBridge, 'get', () => ({
    githubPollDeviceFlowToken: async () => ({
      access_token: 'old', refresh_token: 'first', expires_in: 25, scope: 'gist read:user',
    }),
    githubRefreshDeviceFlowToken: async ({ refreshToken }: { refreshToken: string }) => {
      assert.equal(refreshToken, 'first');
      calls++;
      return { access_token: 'new', refresh_token: 'second', expires_in: 28800 };
    },
    githubApiRequest: async ({ accessToken }: { accessToken: string }) => {
      assert.equal(accessToken, 'new');
      return { status: 404, body: '' };
    },
  }));
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const pending = pollForToken('fixture', 5, Date.now() + 60_000);
  t.mock.timers.tick(5000);
  const tokens = await pending;
  assert.ok(tokens?.expiresAt);
  const adapter = new GitHubAdapter(tokens, 'fixture');
  const persisted: unknown[] = [];
  adapter.setOnTokensRefreshed(token => persisted.push(token));
  await Promise.all([adapter.download(), adapter.downloadRevision('fixture')]);
  assert.equal(calls, 1);
  assert.deepEqual(persisted, [adapter.getTokens()]);
  assert.equal(adapter.getTokens()?.refreshToken, 'second');
  assert.equal(adapter.getTokens()?.scope, 'gist read:user');
  await adapter.download();
  assert.equal(calls, 1);
});

test('signing out during GitHub refresh does not restore the connection', async t => {
  const adapter = new GitHubAdapter({
    tokenType: 'bearer', accessToken: 'old', refreshToken: 'first', expiresAt: 1,
  }, 'fixture');
  t.mock.method(netcattyBridge, 'get', () => ({
    githubRefreshDeviceFlowToken: async () => ({ access_token: 'new', refresh_token: 'second' }),
  }));
  const pending = adapter.download();
  adapter.signOut();
  await assert.rejects(pending, /authorization changed/);
  assert.equal(adapter.getTokens(), null);
});

type FetchCall = {
  url: string;
  headers?: HeadersInit;
};

function installFetchMock(
  handler: (url: string, init?: RequestInit) => Promise<Response> | Response,
): { calls: FetchCall[]; restore: () => void } {
  const calls: FetchCall[] = [];
  const original = globalThis.fetch;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
    calls.push({ url, headers: init?.headers });
    return handler(url, init);
  }) as typeof fetch;
  return {
    calls,
    restore: () => {
      globalThis.fetch = original;
    },
  };
}

const FULL_SYNCED_FILE = {
  meta: {
    version: 3,
    updatedAt: 1_700_000_000_000,
    deviceId: 'device-1',
    deviceName: 'Test',
  },
  payload: `ENC:${'A'.repeat(50_000)}`,
};

const FULL_CONTENT = JSON.stringify(FULL_SYNCED_FILE, null, 2);
// Reproduce #2643: Gist API embeds a truncated mid-string payload (~900 KiB cut).
const TRUNCATED_CONTENT = FULL_CONTENT.slice(0, 900);
const utf8ByteLength = (value: string): number =>
  new TextEncoder().encode(value).byteLength;

test('the desktop routes Gist REST requests through the bridge and forwards cancellation', async t => {
  const cancelled: string[] = [];
  let activeId: string | undefined;
  let finish: ((value: { status: number; statusText: string; body: string }) => void) | undefined;
  const files = { [SYNC_CONSTANTS.SYNC_FILE_NAME]: { content: FULL_CONTENT } };
  t.mock.method(netcattyBridge, 'get', () => ({
    githubApiRequest: async ({ url, method, accessToken, requestId }: {
      url: string; method: string; accessToken: string; requestId?: string;
    }) => {
      assert.equal(accessToken, 'fixture-token');
      if (url.endsWith('/user')) {
        activeId = requestId;
        return new Promise(resolve => { finish = resolve; });
      }
      assert.equal(url, SYNC_CONSTANTS.GITHUB_API_BASE + '/gists/gist-1');
      if (method === 'DELETE') return { status: 204, statusText: 'No Content', body: '' };
      assert.equal(method, 'GET');
      return { status: 200, statusText: 'OK', body: JSON.stringify({ files }) };
    },
    githubCancelApiRequest: async (id: string) => {
      cancelled.push(id);
      finish?.({ status: 200, statusText: 'OK', body: '{}' });
    },
  }));
  const { restore } = installFetchMock(() => assert.fail('desktop Gist REST request used renderer fetch'));
  t.after(restore);
  assert.deepEqual(await downloadSyncGist('fixture-token', 'gist-1'), FULL_SYNCED_FILE);
  await deleteSyncGist('fixture-token', 'gist-1');
  const cancellation = new AbortController();
  const profile = getUserInfo('fixture-token', cancellation.signal);
  assert.ok(activeId);
  cancellation.abort();
  await assert.rejects(profile, { name: 'AbortError' });
  assert.deepEqual(cancelled, [activeId]);
});

test('downloadSyncGist fetches raw_url when Gist API marks the file truncated', async () => {
  const rawUrl = 'https://gist.githubusercontent.com/u/abc/raw/netcatty-vault.json';
  const { calls, restore } = installFetchMock((url) => {
    if (url.includes('/gists/') && !url.includes('raw')) {
      return new Response(
        JSON.stringify({
          id: 'gist-1',
          description: SYNC_CONSTANTS.GIST_DESCRIPTION,
          files: {
            [SYNC_CONSTANTS.SYNC_FILE_NAME]: {
              filename: SYNC_CONSTANTS.SYNC_FILE_NAME,
              content: TRUNCATED_CONTENT,
              truncated: true,
              raw_url: rawUrl,
              size: utf8ByteLength(FULL_CONTENT),
            },
          },
          created_at: '2026-01-01T00:00:00Z',
          updated_at: '2026-01-01T00:00:00Z',
        }),
        { status: 200 },
      );
    }
    if (url === rawUrl) {
      return new Response(FULL_CONTENT, { status: 200 });
    }
    return new Response('not found', { status: 404 });
  });

  try {
    const result = await downloadSyncGist('token-xyz', 'gist-1');
    assert.deepEqual(result, FULL_SYNCED_FILE);
    const rawCall = calls.find((c) => c.url === rawUrl);
    assert.ok(rawCall, 'must fetch raw_url for truncated gist');
    assert.deepEqual(rawCall.headers, {
      Authorization: 'Bearer token-xyz',
      Accept: 'application/vnd.github.raw',
    });
  } finally {
    restore();
  }
});

test('downloadSyncGist falls back to raw_url when embedded content is incomplete JSON', async () => {
  const rawUrl = 'https://gist.githubusercontent.com/u/abc/raw/netcatty-vault.json';
  const { restore } = installFetchMock((url) => {
    if (url.includes('/gists/') && !url.includes('raw')) {
      return new Response(
        JSON.stringify({
          id: 'gist-1',
          description: SYNC_CONSTANTS.GIST_DESCRIPTION,
          files: {
            [SYNC_CONSTANTS.SYNC_FILE_NAME]: {
              filename: SYNC_CONSTANTS.SYNC_FILE_NAME,
              // truncated flag missing (edge case) but content is cut mid-string
              content: TRUNCATED_CONTENT,
              raw_url: rawUrl,
              size: utf8ByteLength(FULL_CONTENT),
            },
          },
          created_at: '2026-01-01T00:00:00Z',
          updated_at: '2026-01-01T00:00:00Z',
        }),
        { status: 200 },
      );
    }
    if (url === rawUrl) {
      return new Response(FULL_CONTENT, { status: 200 });
    }
    return new Response('not found', { status: 404 });
  });

  try {
    const result = await downloadSyncGist('token-xyz', 'gist-1');
    assert.deepEqual(result, FULL_SYNCED_FILE);
  } finally {
    restore();
  }
});

test('downloadSyncGist uses embedded content when file is not truncated', async () => {
  const small = { meta: { version: 1 }, payload: 'small' };
  const body = JSON.stringify(small);
  let rawFetches = 0;
  const { restore } = installFetchMock((url) => {
    if (url.includes('/gists/')) {
      return new Response(
        JSON.stringify({
          id: 'gist-1',
          description: SYNC_CONSTANTS.GIST_DESCRIPTION,
          files: {
            [SYNC_CONSTANTS.SYNC_FILE_NAME]: {
              filename: SYNC_CONSTANTS.SYNC_FILE_NAME,
              content: body,
              truncated: false,
              raw_url: 'https://gist.githubusercontent.com/u/abc/raw/unused',
              size: utf8ByteLength(body),
            },
          },
          created_at: '2026-01-01T00:00:00Z',
          updated_at: '2026-01-01T00:00:00Z',
        }),
        { status: 200 },
      );
    }
    rawFetches += 1;
    return new Response('should not fetch', { status: 500 });
  });

  try {
    const result = await downloadSyncGist('token-xyz', 'gist-1');
    assert.deepEqual(result, small);
    assert.equal(rawFetches, 0);
  } finally {
    restore();
  }
});

test('downloadSyncGist keeps embedded multibyte content without raw fetch', async () => {
  const small = {
    meta: {
      version: 1,
      deviceName: '我的电脑',
    },
    payload: 'small',
  };
  const body = JSON.stringify(small);
  // GitHub reports UTF-8 bytes; string.length is smaller for CJK, which must not
  // be treated as truncation.
  assert.ok(utf8ByteLength(body) > body.length);
  let rawFetches = 0;
  const { restore } = installFetchMock((url) => {
    if (url.includes('/gists/')) {
      return new Response(
        JSON.stringify({
          id: 'gist-1',
          description: SYNC_CONSTANTS.GIST_DESCRIPTION,
          files: {
            [SYNC_CONSTANTS.SYNC_FILE_NAME]: {
              filename: SYNC_CONSTANTS.SYNC_FILE_NAME,
              content: body,
              truncated: false,
              raw_url: 'https://gist.githubusercontent.com/u/abc/raw/unused',
              size: utf8ByteLength(body),
            },
          },
          created_at: '2026-01-01T00:00:00Z',
          updated_at: '2026-01-01T00:00:00Z',
        }),
        { status: 200 },
      );
    }
    rawFetches += 1;
    return new Response('should not fetch', { status: 500 });
  });

  try {
    const result = await downloadSyncGist('token-xyz', 'gist-1');
    assert.deepEqual(result, small);
    assert.equal(rawFetches, 0);
  } finally {
    restore();
  }
});

test('downloadGistRevision also recovers truncated content via raw_url', async () => {
  const rawUrl = 'https://gist.githubusercontent.com/u/abc/raw/rev/netcatty-vault.json';
  const { restore } = installFetchMock((url) => {
    if (url.includes('/gists/gist-1/deadbeef')) {
      return new Response(
        JSON.stringify({
          id: 'gist-1',
          description: SYNC_CONSTANTS.GIST_DESCRIPTION,
          files: {
            [SYNC_CONSTANTS.SYNC_FILE_NAME]: {
              filename: SYNC_CONSTANTS.SYNC_FILE_NAME,
              content: TRUNCATED_CONTENT,
              truncated: true,
              raw_url: rawUrl,
              size: utf8ByteLength(FULL_CONTENT),
            },
          },
          created_at: '2026-01-01T00:00:00Z',
          updated_at: '2026-01-01T00:00:00Z',
        }),
        { status: 200 },
      );
    }
    if (url === rawUrl) {
      return new Response(FULL_CONTENT, { status: 200 });
    }
    return new Response('not found', { status: 404 });
  });

  try {
    const result = await downloadGistRevision('token-xyz', 'gist-1', 'deadbeef');
    assert.deepEqual(result, FULL_SYNCED_FILE);
  } finally {
    restore();
  }
});
