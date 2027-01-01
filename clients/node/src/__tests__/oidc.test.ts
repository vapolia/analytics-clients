import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { OidcTokenProvider, type OidcTokenProviderOptions } from '../oidc.js';
import type { TokenProvider } from '../types.js';
import { collector, INSTALL, newClient } from './support.js';

const DAY_MS = 86_400_000;

let directory: string;
let tokenFile: string;
beforeEach(() => {
  directory = mkdtempSync(join(tmpdir(), 'oidc-'));
  tokenFile = join(directory, 'token');
  writeFileSync(tokenFile, 'pod-token\n');
});
afterEach(() => rmSync(directory, { recursive: true }));

/** A fake exchange: hands out token-1, token-2… for 24 hours, or the queued failures. */
function exchange(options: Partial<OidcTokenProviderOptions> = {}) {
  const state = {
    now: Date.parse('2027-01-01T00:00:00Z'),
    calls: [] as Array<{ url: string; init: RequestInit }>,
    answers: [] as Response[],
    warnings: [] as string[],
  };
  const fetcher = (async (url: string, init: RequestInit) => {
    state.calls.push({ url, init });
    const expiresAt = new Date(state.now + DAY_MS).toISOString().replace('.000Z', '+00:00');
    return state.answers.shift() ?? Response.json({ token: `token-${state.calls.length}`, jti: 'x', expiresAt });
  }) as typeof fetch;
  const provider = new OidcTokenProvider({
    tokenUrl: 'https://analytics.example.com/tokens/testsource',
    oidcTokenPath: tokenFile,
    type: 'server',
    os: 'web',
    build: '2.4.1',
    logger: { warn: (message) => state.warnings.push(message), error: () => undefined },
    now: () => state.now,
    fetch: fetcher,
    ...options,
  });
  return { state, provider };
}

describe('OidcTokenProvider', () => {
  it('asks for nothing before the first use, then sends the contract request', async () => {
    const { state, provider } = exchange();
    expect(state.calls).toHaveLength(0);

    expect(await provider.getToken()).toBe('token-1');
    const { url, init } = state.calls[0]!;
    expect(url).toBe('https://analytics.example.com/tokens/testsource');
    expect(init.method).toBe('POST');
    expect(init.redirect).toBe('manual');
    expect(new Headers(init.headers).get('Authorization')).toBe('Bearer pod-token');
    expect(JSON.parse(String(init.body))).toEqual({ type: 'server', os: 'web', build: '2.4.1' });
  });

  it('asks for a read token without os nor build', async () => {
    const { state, provider } = exchange({ type: 'read', os: undefined, build: undefined });
    await provider.getToken();
    expect(JSON.parse(String(state.calls[0]!.init.body))).toEqual({ type: 'read' });
  });

  it('runs one exchange for parallel callers', async () => {
    const { state, provider } = exchange();
    expect(await Promise.all([provider.getToken(), provider.getToken(), provider.getToken()])).toEqual(['token-1', 'token-1', 'token-1']);
    expect(state.calls).toHaveLength(1);
  });

  it('renews at half-life in the background, with the file read again', async () => {
    const { state, provider } = exchange();
    await provider.getToken();
    state.now += DAY_MS / 2 - 1;
    expect(await provider.getToken()).toBe('token-1');
    expect(state.calls).toHaveLength(1);

    writeFileSync(tokenFile, 'pod-token-2');
    state.now += 1;
    expect(await provider.getToken()).toBe('token-1');
    await expect.poll(() => provider.getToken()).toBe('token-2');
    expect(new Headers(state.calls[1]!.init.headers).get('Authorization')).toBe('Bearer pod-token-2');
  });

  it('keeps the current token when its renewal fails, until it expires', async () => {
    const { state, provider } = exchange();
    await provider.getToken();
    state.answers.push(new Response('', { status: 503 }), new Response('', { status: 503 }));
    state.now += DAY_MS / 2;
    expect(await provider.getToken()).toBe('token-1');
    await expect.poll(() => state.warnings.length).toBe(1);
    state.now += DAY_MS / 2 - 30_000;
    expect(await provider.getToken()).toBeUndefined();
  });

  it('waits a minute between two exchanges, and returns the fallback meanwhile', async () => {
    const { state, provider } = exchange({ fallbackToken: 'fixed' });
    state.answers.push(new Response('', { status: 403 }));
    expect(await provider.getToken()).toBe('fixed');
    state.now += 59_999;
    expect(await provider.getToken()).toBe('fixed');
    expect(state.calls).toHaveLength(1);
    state.now += 1;
    expect(await provider.getToken()).toBe('token-2');
  });

  it('forgets a refused token, and only that one', async () => {
    const { state, provider } = exchange();
    await provider.getToken();
    provider.invalidate('another');
    expect(await provider.getToken()).toBe('token-1');
    state.now += 60_000;
    provider.invalidate('token-1');
    expect(await provider.getToken()).toBe('token-2');
  });

  it.each([
    ['an empty file', () => writeFileSync(tokenFile, ' \n'), undefined],
    ['a missing file', () => rmSync(tokenFile), undefined],
    ['a body without a token', () => undefined, Response.json({ jti: 'x' })],
    ['a body that is not JSON', () => undefined, new Response('secret-body')],
  ])('gives no token for %s, and logs no secret', async (_name, prepare, answer) => {
    const { state, provider } = exchange();
    prepare();
    if (answer) state.answers.push(answer);
    expect(await provider.getToken()).toBeUndefined();
    expect(state.warnings).toHaveLength(1);
    expect(state.warnings[0]).not.toMatch(/pod-token|secret-body/);
  });

  it('refuses unusable options', () => {
    expect(() => exchange({ tokenUrl: 'http://analytics.example.com/tokens/a' })).toThrow(TypeError);
    expect(() => exchange({ tokenUrl: 'nope' })).toThrow(TypeError);
    expect(() => exchange({ oidcTokenPath: '' })).toThrow(TypeError);
    expect(() => exchange({ build: undefined })).toThrow(TypeError);
    expect(() => exchange({ tokenUrl: 'http://127.0.0.1:8080/tokens/a' })).not.toThrow();
  });
});

/** A provider that returns the given tokens in order, then none. */
function tokens(...values: Array<string | undefined>) {
  const invalidated: string[] = [];
  const provider: TokenProvider = { getToken: async () => values.shift(), invalidate: (token) => invalidated.push(token) };
  return { provider, invalidated, values };
}

describe('Client with a token provider', () => {
  it('sends the provided token, and accepts server events', async () => {
    const { requests, fetcher } = collector();
    const client = newClient(fetcher, { token: 'fixed', tokenProvider: tokens('a').provider });
    client.serverSession().withClientAddress('203.0.113.7').track('season_closed');
    await client.flush();
    expect(requests[0]!.headers.get('Authorization')).toBe('Bearer a');
    expect(requests[0]!.headers.get('X-Analytics-Client-Address')).toBe('203.0.113.7');
  });

  it('retries a 401 once with another token', async () => {
    const { requests, fetcher } = collector([401]);
    const { provider, invalidated } = tokens('a', 'b');
    const client = newClient(fetcher, { tokenProvider: provider });
    client.track(INSTALL, {}, 'x');
    await client.flush();
    expect(requests.map((r) => r.headers.get('Authorization'))).toEqual(['Bearer a', 'Bearer b']);
    expect(invalidated).toEqual(['a']);
    expect(client.stats()).toMatchObject({ sent: 1, dropped: 0, requests: 2 });
  });

  it('keeps the events after a second 401, and sends them at the next flush', async () => {
    const { requests, fetcher } = collector([401, 401]);
    const client = newClient(fetcher, { tokenProvider: tokens('a', 'b', 'c').provider });
    client.track(INSTALL, {}, 'x');
    await client.flush();
    expect(client.stats()).toMatchObject({ sent: 0, dropped: 0, requests: 2 });
    client.track(INSTALL, {}, 'y');
    await client.flush();
    expect((requests[2]!.body.events as Array<{ name: string }>).map((e) => e.name)).toEqual(['x', 'y']);
    expect(client.stats()).toMatchObject({ sent: 2, dropped: 0 });
  });

  it('keeps events without a token within queueCapacity, then sends them in batches', async () => {
    const { requests, fetcher } = collector();
    const { provider, values } = tokens();
    const client = newClient(fetcher, { tokenProvider: provider, advanced: { batchSize: 2, queueCapacity: 5 } });
    for (let i = 0; i < 3; i += 1) client.track(INSTALL, {}, `e${i}`);
    await client.flush();
    for (let i = 3; i < 7; i += 1) client.track(INSTALL, {}, `e${i}`);
    expect(requests).toHaveLength(0);
    expect(client.stats()).toMatchObject({ accepted: 5, dropped: 2 });

    values.push('a', 'a', 'a');
    await client.flush();
    expect(requests.flatMap((r) => (r.body.events as Array<{ name: string }>).map((e) => e.name)).sort()).toEqual(['e0', 'e1', 'e2', 'e3', 'e4']);
    expect(requests.every((r) => (r.body.events as unknown[]).length <= 2)).toBe(true);
    client.track(INSTALL, {}, 'again');
    expect(client.stats().accepted).toBe(6);
  });

  it('drops what it keeps when it closes without a token', async () => {
    const { fetcher } = collector();
    const client = newClient(fetcher, { tokenProvider: tokens().provider });
    client.track(INSTALL, {}, 'x');
    await client.flush();
    await client.close();
    expect(client.stats()).toMatchObject({ sent: 0, dropped: 1 });
  });

  it('does not keep the events of a visitor who opposed meanwhile', async () => {
    const { requests, fetcher } = collector();
    let release: (token: string | undefined) => void = () => undefined;
    const asked: Array<Promise<string | undefined>> = [new Promise((done) => (release = done)), Promise.resolve('a')];
    const client = newClient(fetcher, { tokenProvider: { getToken: () => asked.shift()!, invalidate: () => undefined } });
    client.track(INSTALL, {}, 'x');
    const flushed = client.flush();
    client.discard(INSTALL);
    release(undefined);
    await flushed;
    await client.flush();
    expect(requests).toHaveLength(0);
    expect(client.stats().dropped).toBe(1);
  });

  it('contains a provider that throws', async () => {
    const { fetcher } = collector();
    const client = newClient(fetcher, { tokenProvider: { getToken: () => Promise.reject(new Error('boom')), invalidate: () => undefined } });
    client.track(INSTALL, {}, 'x');
    await client.flush();
    expect(client.stats()).toMatchObject({ dropped: 0, requests: 0 });
  });
});
