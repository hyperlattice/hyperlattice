import { loadImage, loadVideo, openFrames, readFile, unloadVideo } from "./files";
import type { FileKind } from "./options";

/** Someone's own picture or video, ready to be shown or to be drawn with characters. */
export interface Media {
  /** Shows it as it is, and is what characters are made from. */
  readonly element: HTMLImageElement | HTMLVideoElement | HTMLCanvasElement;
  readonly width: number;
  readonly height: number;
  /** How it moves: on its own once it plays, by asking for its frames, or not at all. */
  readonly moves: "itself" | "frames" | false;
  play(speed: number): void;
  pause(): void;
  /** Goes on by this many seconds. For one that moves by its frames. */
  advance(seconds: number): void;
  close(): void;
}

const nothing = () => {};

async function openAnimation(blob: Blob): Promise<Media | null> {
  const decoder = await openFrames(blob);
  if (decoder === null) return null;
  const count = decoder.tracks.selectedTrack!.frameCount;
  const canvas = document.createElement("canvas");
  const context = canvas.getContext("2d");
  if (!context) {
    decoder.close();
    return null;
  }
  let next = 0;
  let left = 0;
  let busy = false;
  let closed = false;
  const show = async () => {
    busy = true;
    try {
      const { image } = await decoder.decode({ frameIndex: next });
      if (canvas.width !== image.displayWidth || canvas.height !== image.displayHeight) {
        canvas.width = image.displayWidth;
        canvas.height = image.displayHeight;
      } else context.clearRect(0, 0, canvas.width, canvas.height);
      context.drawImage(image, 0, 0);
      // Browsers slow frames without a duration down to a tenth of a second.
      const duration = (image.duration ?? 0) / 1_000_000;
      left += duration < 0.02 ? 0.1 : duration;
      image.close();
      next = (next + 1) % count;
    } finally {
      busy = false;
    }
  };
  try {
    await show();
  } catch (cause) {
    decoder.close();
    throw cause;
  }
  return {
    element: canvas,
    width: canvas.width,
    height: canvas.height,
    moves: "frames",
    play: nothing,
    pause: nothing,
    advance: (seconds) => {
      left -= seconds;
      if (left > 0 || busy || closed) return;
      // Frames that were missed are not caught up on.
      left = Math.max(left, -0.1);
      // A frame that can't be read leaves the last one standing.
      show().catch(() => (closed = true));
    },
    close: () => {
      closed = true;
      decoder.close();
    },
  };
}

export async function openMedia(kind: FileKind, id: string): Promise<Media> {
  const blob = await readFile(id);
  if (blob === null) throw new Error("The file is gone");
  if (kind === "animation") {
    const animation = await openAnimation(blob);
    if (animation) return animation;
  }
  const url = URL.createObjectURL(blob);
  try {
    if (kind === "video") {
      const video = await loadVideo(url);
      return {
        element: video,
        width: video.videoWidth,
        height: video.videoHeight,
        moves: "itself",
        play: (speed) => {
          video.playbackRate = Math.min(4, Math.max(0.1, speed));
          // Refused only while the window is hidden; it is asked again when it is back.
          video.play().catch(nothing);
        },
        pause: () => video.pause(),
        advance: nothing,
        close: () => {
          unloadVideo(video);
          URL.revokeObjectURL(url);
        },
      };
    }
    const image = await loadImage(url);
    return {
      element: image,
      width: image.naturalWidth,
      height: image.naturalHeight,
      moves: false,
      play: nothing,
      pause: nothing,
      advance: nothing,
      close: () => URL.revokeObjectURL(url),
    };
  } catch (cause) {
    URL.revokeObjectURL(url);
    throw cause;
  }
}
