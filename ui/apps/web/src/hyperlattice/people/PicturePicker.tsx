import { useRef, useState } from "react";

import { Button } from "../../components/ui/button";
import { device, useAction, useLinks } from "../links";
import { Problem } from "./parts";

const MAX_FILE = 20 * 1024 * 1024;
const MAX_PIXELS = 100_000_000;
/** 16 KB as Base64. See `MAX_BYTES` in crates/daemon/src/links/pictures.rs. */
const MAX_TEXT = Math.floor((16 * 1024) / 3) * 4;

/**
 * Finds out the size without decoding the picture, which takes 4 bytes for every pixel. An <img>
 * is only decoded when it is drawn. `createImageBitmap` and `decode()` would do it right away.
 */
const load = (image: HTMLImageElement, url: string) =>
  new Promise<void>((resolve, reject) => {
    const fail = () =>
      reject(new Error("Couldn’t read this picture. Try a PNG, JPEG or WebP file."));
    image.onerror = fail;
    image.onload = () => (image.naturalWidth && image.naturalHeight ? resolve() : fail());
    image.src = url;
  });

/** Not every window can write WebP. It makes a PNG then, which is far too large for a photo. */
function encode(canvas: HTMLCanvasElement, context: CanvasRenderingContext2D) {
  const first = canvas.toDataURL("image/webp", 0.85);
  if (first.startsWith("data:image/webp")) return first;
  const { data } = context.getImageData(0, 0, canvas.width, canvas.height);
  for (let alpha = 3; alpha < data.length; alpha += 4) {
    if (data[alpha] !== 255) return first;
  }
  return canvas.toDataURL("image/jpeg", 0.85);
}

/** Crop locally and send only the thumbnail, without the original file's metadata. */
async function thumbnail(file: File) {
  if (file.size > MAX_FILE) throw new Error("Choose a picture under 20 MB.");
  const url = URL.createObjectURL(file);
  const image = new Image();
  try {
    await load(image, url);
    // Already turned the way the camera was held.
    const { naturalWidth, naturalHeight } = image;
    if (naturalWidth * naturalHeight > MAX_PIXELS) {
      throw new Error("This picture has too many pixels. Choose a smaller one.");
    }
    const side = Math.min(naturalWidth, naturalHeight);
    let source: HTMLImageElement | HTMLCanvasElement = image;
    for (const size of [192, 128, 96, 56]) {
      const canvas = document.createElement("canvas");
      canvas.width = canvas.height = size;
      const context = canvas.getContext("2d", { willReadFrequently: true });
      if (!context) throw new Error("Couldn’t resize this picture.");
      context.imageSmoothingQuality = "high";
      if (source === image) {
        const x = (naturalWidth - side) / 2;
        const y = (naturalHeight - side) / 2;
        context.drawImage(image, x, y, side, side, 0, 0, size, size);
        // Resize the small crop on retries instead of resampling a full camera photo.
        source = canvas;
        image.removeAttribute("src");
      } else {
        context.drawImage(source, 0, 0, size, size);
      }
      const data = encode(canvas, context).split(",")[1];
      if (data && data.length <= MAX_TEXT) return data;
    }
    throw new Error("Couldn’t make this picture small enough. Try another one.");
  } finally {
    // Lets go of the decoded picture now, not whenever the element is collected.
    image.removeAttribute("src");
    URL.revokeObjectURL(url);
  }
}

export function PicturePicker() {
  const { links } = useLinks();
  const { busy, problem, run } = useAction();
  const [removing, setRemoving] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const choose = useRef<HTMLButtonElement>(null);
  const save = (file: File) => {
    setRemoving(false);
    void run(async () => device.setPicture(await thumbnail(file)));
  };
  const remove = async () => {
    setRemoving(true);
    // The button that was pressed is gone after this.
    if (await run(() => device.setPicture(null))) choose.current?.focus();
  };
  return (
    <>
      <input
        hidden
        type="file"
        aria-label="Profile picture"
        accept="image/jpeg,image/png,image/webp"
        ref={input}
        onChange={(event) => {
          const file = event.currentTarget.files?.[0];
          event.currentTarget.value = "";
          if (file) save(file);
        }}
      />
      {/* Not `disabled` while busy: that would take the focus away. */}
      <div className="flex flex-wrap gap-1">
        <Button
          type="button"
          size="sm"
          variant="outline"
          ref={choose}
          disabled={!links}
          aria-disabled={busy}
          onClick={() => !busy && input.current?.click()}
        >
          {busy && !removing ? "Saving…" : links?.picture ? "Change picture" : "Add picture"}
        </Button>
        {links?.picture ? (
          <Button
            type="button"
            size="sm"
            variant="ghost"
            aria-disabled={busy}
            onClick={() => !busy && void remove()}
          >
            {busy && removing ? "Removing…" : "Remove picture"}
          </Button>
        ) : null}
      </div>
      <Problem>{problem}</Problem>
    </>
  );
}
