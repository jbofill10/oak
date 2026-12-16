// What the artifacts panel needs to know about artifacts: how to name and
// order them, and how to get at Oak's stored copies.

import { api } from '../api';
import type { Artifact, ArtifactKind, ArtifactVersion, ScratchFile } from '../types';

export function latest(artifact: Artifact): ArtifactVersion {
  return artifact.versions[artifact.versions.length - 1];
}

/** What to call a version: what the document calls itself, else its file name. */
export function titleOf(version: ArtifactVersion): string {
  return version.title || version.name;
}

/** The panel lists artifacts by kind, in this order. */
export const SECTIONS: { kind: ArtifactKind; title: string }[] = [
  { kind: 'plan', title: 'Plan' },
  { kind: 'document', title: 'Documents' },
  { kind: 'picture', title: 'Pictures' },
];

/** Artifacts as the panel lists them: by kind, and within a kind the newest first. */
export function ordered(artifacts: Artifact[]): Artifact[] {
  const rank = (a: Artifact) => SECTIONS.findIndex((s) => s.kind === a.kind);
  return [...artifacts].sort((a, b) => rank(a) - rank(b) || latest(b).ts - latest(a).ts);
}

export function fileSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(bytes < 10 * 1024 ? 1 : 0)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

/** How a version can be shown inside the panel. */
export type Shape = 'markdown' | 'page' | 'picture' | 'text' | 'other';

export function shapeOf(mime: string): Shape {
  if (mime === 'text/markdown') return 'markdown';
  if (mime === 'text/html') return 'page';
  if (mime.startsWith('image/')) return 'picture';
  if (mime.startsWith('text/') || mime === 'application/json') return 'text';
  return 'other';
}

const TYPES: Record<string, string> = {
  md: 'text/markdown',
  markdown: 'text/markdown',
  html: 'text/html',
  htm: 'text/html',
  svg: 'image/svg+xml',
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  pdf: 'application/pdf',
  zip: 'application/zip',
  gz: 'application/gzip',
  tar: 'application/x-tar',
  sqlite: 'application/vnd.sqlite3',
  db: 'application/vnd.sqlite3',
  wasm: 'application/wasm',
  mp4: 'video/mp4',
  webm: 'video/webm',
  mp3: 'audio/mpeg',
  wav: 'audio/wav',
};

/** A scratch file's type, going by its name. Scripts, logs and data read as text. */
export function typeOf(path: string): string {
  const name = path.slice(path.lastIndexOf('/') + 1);
  const dot = name.lastIndexOf('.');
  return (dot > 0 && TYPES[name.slice(dot + 1).toLowerCase()]) || 'text/plain';
}

// A stored version never changes, so what was read once is kept.
const bytes = new Map<string, Promise<ArrayBuffer>>();
const urls = new Map<string, string>();
const KEEP = 120;

function read(sessionId: string, file: string): Promise<ArrayBuffer> {
  const key = `${sessionId}/${file}`;
  let hit = bytes.get(key);
  if (!hit) {
    hit = api.artifactRead(sessionId, file).then((data) => (data instanceof ArrayBuffer ? data : new Uint8Array(data as ArrayLike<number>).buffer));
    bytes.set(key, hit);
    hit.catch(() => bytes.delete(key));
    if (bytes.size > KEEP) {
      const oldest = bytes.keys().next().value as string;
      bytes.delete(oldest);
      const url = urls.get(oldest);
      if (url) URL.revokeObjectURL(url);
      urls.delete(oldest);
    }
  }
  return hit;
}

export async function textOf(sessionId: string, version: ArtifactVersion): Promise<string> {
  return new TextDecoder().decode(await read(sessionId, version.file));
}

/** An address the page can show a stored picture from. */
export async function urlOf(sessionId: string, version: ArtifactVersion): Promise<string> {
  const key = `${sessionId}/${version.file}`;
  const data = await read(sessionId, version.file);
  let url = urls.get(key);
  if (!url) {
    url = URL.createObjectURL(new Blob([data], { type: version.mime }));
    urls.set(key, url);
  }
  return url;
}

/** What a scratch file holds right now. Nothing is kept: the file may change or go at any time. */
export async function scratchText(sessionId: string, file: ScratchFile): Promise<string> {
  const data = new Uint8Array(await api.scratchRead(sessionId, file.path));
  // Text has no zero bytes; a file that does is something else under a plain name.
  if (data.subarray(0, 8000).includes(0)) throw new Error('This is not a text file. Open it to see it.');
  return new TextDecoder().decode(data);
}

/** An address the page can show a scratch picture from, for as long as `release` is not called. */
export async function scratchUrl(sessionId: string, file: ScratchFile): Promise<{ url: string; release: () => void }> {
  const data = await api.scratchRead(sessionId, file.path);
  const url = URL.createObjectURL(new Blob([data], { type: typeOf(file.path) }));
  return { url, release: () => URL.revokeObjectURL(url) };
}

/**
 * A page an agent wrote, made safe to show inside Oak: the frame it goes in
 * runs no scripts, and this policy keeps it from loading anything from
 * elsewhere, which would tell a remote server whatever is in the address.
 */
export function sealed(html: string): string {
  const policy = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:";
  return `<meta http-equiv="Content-Security-Policy" content="${policy}">${html}`;
}
