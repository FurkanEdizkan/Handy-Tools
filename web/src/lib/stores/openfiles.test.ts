import { describe, expect, it, vi } from 'vitest';

import { claimOpenFiles, routeOpenFiles, takePendingExtract } from './openfiles';

const push = vi.fn();

describe('routeOpenFiles', () => {
  it('sends archives to Extract when nothing claims them', () => {
    routeOpenFiles(['/d/a.zip', '/d/photo.png', '/d/b.tar.gz'], push);
    expect(push).toHaveBeenLastCalledWith('/tool/archive-extract');
    expect(takePendingExtract()).toEqual(['/d/a.zip', '/d/b.tar.gz']);
    expect(takePendingExtract()).toEqual([]);
  });

  it('ignores non-archives when nothing claims them', () => {
    push.mockClear();
    routeOpenFiles(['/d/photo.png'], push);
    expect(push).not.toHaveBeenCalled();
  });

  it('gives files to the newest mounted claimer', () => {
    const older = vi.fn();
    const newer = vi.fn();
    const releaseOlder = claimOpenFiles(older);
    const releaseNewer = claimOpenFiles(newer);
    routeOpenFiles(['/d/a.png'], push);
    expect(newer).toHaveBeenCalledWith(['/d/a.png']);
    expect(older).not.toHaveBeenCalled();
    releaseNewer();
    routeOpenFiles(['/d/b.png'], push);
    expect(older).toHaveBeenCalledWith(['/d/b.png']);
    releaseOlder();
  });
});
