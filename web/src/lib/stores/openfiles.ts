/**
 * openfiles.ts — routes files handed to the desktop app from outside:
 * dropped on the window, "Open with Handy Tools", or a second launch.
 *
 * A mounted Dropzone claims them (the page you're on gets the files). With no
 * Dropzone on screen, archives go to the Extract page; anything else is
 * ignored.
 */
import { isArchive } from '../pages/run';

type Claimer = (paths: string[]) => void;

const claimers: Claimer[] = [];
let pendingExtract: string[] = [];

/** claimOpenFiles makes h receive opened files while mounted; returns a release. */
export function claimOpenFiles(h: Claimer): () => void {
  claimers.push(h);
  return () => {
    const i = claimers.lastIndexOf(h);
    if (i >= 0) claimers.splice(i, 1);
  };
}

/**
 * routeOpenFiles delivers paths to the newest claimer, or to Extract via
 * navigate (the router's push, passed in so this module stays router-free).
 */
export function routeOpenFiles(paths: string[], navigate: (path: string) => unknown): void {
  if (paths.length === 0) return;
  const claimer = claimers.at(-1);
  if (claimer) {
    claimer(paths);
    return;
  }
  const archives = paths.filter(isArchive);
  if (archives.length === 0) return;
  pendingExtract = archives;
  navigate('/tool/archive-extract');
}

/** takePendingExtract hands the Extract page the archives routed to it, once. */
export function takePendingExtract(): string[] {
  const p = pendingExtract;
  pendingExtract = [];
  return p;
}
