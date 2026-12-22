import type { FileKind, Own } from "./options";

const MB = 1024 * 1024;
const MAX_IMAGE = 30 * MB;
const MAX_VIDEO = 150 * MB;
/** Larger photos are made smaller before they are kept: no window shows more of them. */
const MAX_SIDE = 2_880;

const TYPES: Record<string, string> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  webp: "image/webp",
  avif: "image/avif",
  gif: "image/gif",
  svg: "image/svg+xml",
  mp4: "video/mp4",
  webm: "video/webm",
  txt: "text/plain",
  asc: "text/plain",
  nfo: "text/plain",
};
const KNOWN = new Set(Object.values(TYPES));
/** For the file picker. */
export const ACCEPT = [...KNOWN, ...Object.keys(TYPES).map((ending) => `.${ending}`)].join(",");

/** Its message is written for the person who chose the file. */
export class FileProblem extends Error {}

export interface FileFacts {
  readonly name: string;
  readonly type: string;
  readonly size: number;
}

/** What to read the file as. Throws a `FileProblem` for a file that can't be used. */
export function typeOf(file: FileFacts): string {
  const name = file.name || "This file";
  const ending = /\.([a-z0-9]+)$/i.exec(file.name)?.[1]?.toLowerCase() ?? "";
  const type = KNOWN.has(file.type) ? file.type : file.type === "" ? TYPES[ending] : undefined;
  if (type === undefined) {
    throw new FileProblem(
      `${name} can't be a background. Use a PNG, JPEG, WebP, AVIF, GIF or SVG image, an MP4 or WebM video, or a text file.`,
    );
  }
  if (file.size === 0) throw new FileProblem(`${name} is empty.`);
  const most = type.startsWith("video/") ? MAX_VIDEO : MAX_IMAGE;
  if (file.size > most) {
    throw new FileProblem(
      `${name} has ${Math.ceil(file.size / MB)} MB. ${type.startsWith("video/") ? "A video" : "An image"} can have up to ${most / MB} MB.`,
    );
  }
  return type;
}

/** The browser's own decoder for moving pictures. Not every browser has it. */
export async function openFrames(blob: Blob): Promise<ImageDecoder | null> {
  if (typeof ImageDecoder === "undefined" || !(await ImageDecoder.isTypeSupported(blob.type))) {
    return null;
  }
  const decoder = new ImageDecoder({ data: await blob.arrayBuffer(), type: blob.type });
  try {
    await Promise.all([decoder.tracks.ready, decoder.completed]);
    if ((decoder.tracks.selectedTrack?.frameCount ?? 0) > 0) return decoder;
  } catch {
    // An ordinary <img> may still be able to show it.
  }
  decoder.close();
  return null;
}

async function moves(blob: Blob): Promise<boolean> {
  if (blob.type === "image/svg+xml" || blob.type === "image/jpeg") return false;
  const frames = await openFrames(blob);
  if (frames === null) return blob.type === "image/gif";
  const count = frames.tracks.selectedTrack?.frameCount ?? 1;
  frames.close();
  return count > 1;
}

/** Loads the picture. SVG only ever goes through an <img>, where its scripts don't run. */
export async function loadImage(url: string): Promise<HTMLImageElement> {
  const image = new Image();
  image.decoding = "async";
  image.src = url;
  await image.decode();
  if (image.naturalWidth === 0 || image.naturalHeight === 0) throw new Error("It has no size");
  return image;
}

export async function loadVideo(url: string): Promise<HTMLVideoElement> {
  const video = document.createElement("video");
  video.muted = true;
  video.loop = true;
  video.playsInline = true;
  video.disablePictureInPicture = true;
  video.disableRemotePlayback = true;
  video.preload = "auto";
  await new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("It took too long")), 20_000);
    const finish = (then: () => void) => () => {
      clearTimeout(timer);
      then();
    };
    video.addEventListener("loadeddata", finish(resolve), { once: true });
    video.addEventListener(
      "error",
      finish(() => reject(video.error ?? new Error("It does not play"))),
      { once: true },
    );
    video.src = url;
  });
  if (video.videoWidth === 0) throw new Error("It has no picture");
  return video;
}

/** Lets go of the file: a video keeps reading it until its source is gone. */
export function unloadVideo(video: HTMLVideoElement) {
  video.pause();
  video.removeAttribute("src");
  video.load();
}

async function smaller(blob: Blob, image: HTMLImageElement): Promise<Blob> {
  const scale = MAX_SIDE / Math.max(image.naturalWidth, image.naturalHeight);
  if (scale >= 1 || blob.type === "image/svg+xml") return blob;
  const canvas = document.createElement("canvas");
  canvas.width = Math.max(1, Math.round(image.naturalWidth * scale));
  canvas.height = Math.max(1, Math.round(image.naturalHeight * scale));
  const context = canvas.getContext("2d");
  if (!context) return blob;
  context.imageSmoothingQuality = "high";
  context.drawImage(image, 0, 0, canvas.width, canvas.height);
  const made = await new Promise<Blob | null>((resolve) =>
    canvas.toBlob(resolve, "image/webp", 0.9),
  );
  return made ?? blob;
}

/** Checks that the browser can really show the file, and keeps it. */
export async function keepFile(file: File): Promise<Own> {
  const type = typeOf(file);
  if (type === "text/plain") {
    const text = await file.text();
    if (text.trim() === "" || text.includes("\0")) {
      throw new FileProblem(`${file.name} has no text in it.`);
    }
    return { kind: "text", text };
  }
  let blob = file.slice(0, file.size, type);
  let kind: FileKind = "video";
  const url = URL.createObjectURL(blob);
  try {
    if (type.startsWith("video/")) {
      unloadVideo(await loadVideo(url));
    } else {
      const image = await loadImage(url);
      kind = (await moves(blob)) ? "animation" : "image";
      if (kind === "image") blob = await smaller(blob, image);
    }
  } catch (cause) {
    throw new FileProblem(
      `${file.name || "This file"} can't be shown. It may be damaged, or this ${type.startsWith("video/") ? "video" : "image"} uses a format that is not supported here.`,
      { cause },
    );
  } finally {
    URL.revokeObjectURL(url);
  }
  const id = crypto.randomUUID();
  await writeFile(id, blob);
  return { kind, id, name: file.name };
}

const DATABASE = "hyperlattice-background";
const STORE = "files";
/** Files that this browser refused to keep. They last until the app is closed. */
const unsaved = new Map<string, Blob>();

const done = <T>(request: IDBRequest<T>): Promise<T> =>
  new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error ?? new Error("The browser's storage failed"));
  });

async function inStore<T>(
  mode: IDBTransactionMode,
  work: (store: IDBObjectStore) => Promise<T>,
): Promise<T> {
  const opening = indexedDB.open(DATABASE, 1);
  opening.onupgradeneeded = () => opening.result.createObjectStore(STORE);
  const database = await done(opening);
  try {
    const transaction = database.transaction(STORE, mode);
    const finished = new Promise<void>((resolve, reject) => {
      transaction.oncomplete = () => resolve();
      transaction.onabort = () => reject(transaction.error ?? new Error("Not enough space"));
    });
    // A failed request rejects both; the one below is reported.
    finished.catch(() => undefined);
    const result = await work(transaction.objectStore(STORE));
    if (mode === "readwrite") await finished;
    return result;
  } finally {
    database.close();
  }
}

async function writeFile(id: string, blob: Blob) {
  try {
    await inStore("readwrite", (store) => done(store.put(blob, id)));
  } catch {
    unsaved.set(id, blob);
  }
}

/** Whether the file is still there after the app was closed. */
export const isKept = (id: string) => !unsaved.has(id);

export async function readFile(id: string): Promise<Blob | null> {
  const blob: unknown =
    unsaved.get(id) ?? (await inStore("readonly", (store) => done(store.get(id))));
  return blob instanceof Blob ? blob : null;
}

/** Removes every file but this one. */
export async function forgetOtherFiles(id: string | null): Promise<void> {
  for (const key of unsaved.keys()) if (key !== id) unsaved.delete(key);
  try {
    await inStore("readwrite", async (store) => {
      for (const key of await done(store.getAllKeys()))
        if (key !== id) await done(store.delete(key));
    });
  } catch {
    // They are removed the next time a file is chosen.
  }
}
