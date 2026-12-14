// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

type HostWindow = Window & { ipc?: { postMessage(message: string): void } };

type Posted = { id: number; method: string; params: unknown };

/** The lb-wry native IPC entry the host installs; records every request. */
function installHost(): Posted[] {
  const posted: Posted[] = [];
  (window as HostWindow).ipc = {
    postMessage: (message: string) => {
      posted.push(JSON.parse(message));
    },
  };
  return posted;
}

/** What the bridge evaluates for one request: `{id, result}` or `{id, error}`. */
function reply(id: number, detail: Record<string, unknown>): void {
  window.dispatchEvent(new CustomEvent('dtk:response', { detail: { id, ...detail } }));
}

/** What `DtkWebView::dispatch_event` delivers: `{event, payload}`. */
function hostEvent(event: string, payload: unknown): void {
  window.dispatchEvent(new CustomEvent('dtk:event', { detail: { event, payload } }));
}

/** Flush the microtasks between a reply dispatch and its continuation. */
async function settled(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
}

describe('gpui-host runtime', () => {
  beforeEach(() => {
    // The runtime keeps its request sequence and pending tables at module
    // scope; every case starts from a fresh mount.
    vi.resetModules();
  });

  afterEach(() => {
    delete (window as HostWindow).ipc;
  });

  it('resolves a plain reply with the host result', async () => {
    const runtime = await import('./runtime');
    const posted = installHost();
    const promise = runtime.invokeHost<number>('invoke', { cmd: 'get_version', args: null });
    expect(posted).toHaveLength(1);
    expect(posted[0]).toMatchObject({ method: 'invoke', params: { cmd: 'get_version' } });

    reply(posted[0].id, { result: 42 });
    await expect(promise).resolves.toBe(42);
  });

  it('rejects a plain error reply with the host message', async () => {
    const runtime = await import('./runtime');
    const posted = installHost();
    const promise = runtime.invokeHost('invoke', { cmd: 'git_status', args: null });

    reply(posted[0].id, { error: 'unhandled by host hook: invoke' });
    await expect(promise).rejects.toThrow('unhandled by host hook: invoke');
  });

  it('treats a null result as a resolved reply', async () => {
    const runtime = await import('./runtime');
    const posted = installHost();
    const promise = runtime.invokeHost('path.dir', { kind: 'home' });

    reply(posted[0].id, { result: null });
    await expect(promise).resolves.toBeNull();
  });

  it('holds a deferred acknowledgement until the outcome event names its token', async () => {
    const runtime = await import('./runtime');
    const posted = installHost();
    const outcome = vi.fn();
    const promise = runtime
      .invokeHost<{ models: string[] }>('invoke', { cmd: 'speech_list_models', args: null })
      .then(value => {
        outcome(value);
        return value;
      });

    reply(posted[0].id, { result: { __gpuiHostDeferred__: 7 } });
    await settled();
    // The acknowledgement only parks the request; the outcome is still owed.
    expect(outcome).not.toHaveBeenCalled();
    // The control event needs no subscription round trip.
    expect(posted).toHaveLength(1);

    hostEvent(runtime.INVOKE_RESULT_EVENT, { token: 7, result: { models: ['a'] } });
    await expect(promise).resolves.toEqual({ models: ['a'] });
  });

  it('rejects a deferred command with the host error text', async () => {
    const runtime = await import('./runtime');
    const posted = installHost();
    const promise = runtime.invokeHost('invoke', { cmd: 'worktree_remove', args: null });

    reply(posted[0].id, { result: { __gpuiHostDeferred__: 3 } });
    await settled();

    hostEvent(runtime.INVOKE_RESULT_EVENT, { token: 3, error: 'worktree is busy' });
    await expect(promise).rejects.toThrow('worktree is busy');
  });

  it('delivers a null outcome for a deferred token', async () => {
    const runtime = await import('./runtime');
    const posted = installHost();
    const promise = runtime.invokeHost('invoke', { cmd: 'speech_delete_model', args: null });

    reply(posted[0].id, { result: { __gpuiHostDeferred__: 5 } });
    await settled();
    hostEvent(runtime.INVOKE_RESULT_EVENT, { token: 5, result: null });

    await expect(promise).resolves.toBeNull();
  });

  it('ignores an outcome for an unknown token', async () => {
    const runtime = await import('./runtime');
    installHost();
    hostEvent(runtime.INVOKE_RESULT_EVENT, { token: 99, result: 'late' });

    const posted = installHost();
    const promise = runtime.invokeHost('invoke', { cmd: 'worktree_list', args: null });
    reply(posted[0].id, { result: { __gpuiHostDeferred__: 1 } });
    await settled();
    hostEvent(runtime.INVOKE_RESULT_EVENT, { token: 99, error: 'late failure' });

    hostEvent(runtime.INVOKE_RESULT_EVENT, { token: 1, result: 'real' });
    await expect(promise).resolves.toBe('real');
  });

  it('keeps a result that merely carries the deferred key beside other fields', async () => {
    const runtime = await import('./runtime');
    const posted = installHost();
    const payload = { __gpuiHostDeferred__: 1, other: 'value' };
    const promise = runtime.invokeHost('invoke', { cmd: 'get_config', args: null });

    reply(posted[0].id, { result: payload });
    await expect(promise).resolves.toEqual(payload);
  });

  it('routes a subscribed product event to its listener only', async () => {
    const runtime = await import('./runtime');
    const posted = installHost();
    const seen: unknown[] = [];
    const other: unknown[] = [];
    await runtime.listenHost('worktree://changed', payload => seen.push(payload));
    await runtime.listenHost('speech://model-status-changed', payload => other.push(payload));
    expect(posted.map(request => request.params)).toEqual([
      { event: 'worktree://changed' },
      { event: 'speech://model-status-changed' },
    ]);

    hostEvent('worktree://changed', { projectWorkspacePath: '/repo' });
    expect(seen).toEqual([{ projectWorkspacePath: '/repo' }]);
    expect(other).toEqual([]);
  });
});
