// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { initialFiles, isDesktop, onOpenFiles, pickFiles, pickFolder, reveal } from './native';

afterEach(() => {
  delete (window as unknown as { go?: unknown }).go;
  delete (window as unknown as { runtime?: unknown }).runtime;
});

/** installApp stubs the Wails-injected window.go.main.App. */
function installApp(app: Record<string, unknown>): void {
  (window as unknown as { go: unknown }).go = { main: { App: app } };
}

describe('native — plain browser (no Wails runtime)', () => {
  it('isDesktop is false and the pickers resolve empty', async () => {
    expect(isDesktop()).toBe(false);
    expect(await pickFiles()).toEqual([]);
    expect(await pickFolder()).toBe('');
    await expect(reveal('/x')).resolves.toBeUndefined();
    expect(await initialFiles()).toEqual([]);
    expect(() => onOpenFiles(() => {})()).not.toThrow();
  });
});

describe('native — open files (Wails runtime present)', () => {
  it('relays handy:open-files events and launch files', async () => {
    let handler: ((...d: unknown[]) => void) | undefined;
    const off = vi.fn();
    (window as unknown as { runtime: unknown }).runtime = {
      EventsOn: (name: string, cb: (...d: unknown[]) => void) => {
        expect(name).toBe('handy:open-files');
        handler = cb;
        return off;
      },
    };
    installApp({ InitialFiles: vi.fn(async () => ['/a.zip']) });

    const got: string[][] = [];
    const unsub = onOpenFiles((p) => got.push(p));
    handler?.(['/b.tar.gz']);
    unsub();
    expect(got).toEqual([['/b.tar.gz']]);
    expect(off).toHaveBeenCalled();
    expect(await initialFiles()).toEqual(['/a.zip']);
  });
});

describe('native — desktop (Wails runtime present)', () => {
  it('isDesktop is true and the pickers call through to the bindings', async () => {
    installApp({
      PickFiles: vi.fn(async () => ['/abs/a.png', '/abs/b.png']),
      PickFolder: vi.fn(async () => '/abs/out'),
      Reveal: vi.fn(async () => undefined),
    });
    expect(isDesktop()).toBe(true);
    expect(await pickFiles()).toEqual(['/abs/a.png', '/abs/b.png']);
    expect(await pickFolder()).toBe('/abs/out');
    await expect(reveal('/abs/a.png')).resolves.toBeUndefined();
  });

  it('a rejected binding degrades to the empty result', async () => {
    installApp({
      PickFiles: vi.fn(async () => {
        throw new Error('dialog failed');
      }),
      PickFolder: vi.fn(async () => {
        throw new Error('dialog failed');
      }),
      Reveal: vi.fn(async () => undefined),
    });
    expect(await pickFiles()).toEqual([]);
    expect(await pickFolder()).toBe('');
  });
});
