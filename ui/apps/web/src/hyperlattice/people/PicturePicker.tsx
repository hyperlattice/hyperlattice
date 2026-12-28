import { useRef } from "react";

import { Button } from "../../components/ui/button";
import { device, useAction, useLinks } from "../links";
import { Problem } from "./parts";

/** Crop locally and send only the thumbnail, without the original file's metadata. */
async function thumbnail(file: File) {
  if (file.size > 20 * 1024 * 1024) throw new Error("Choose a picture under 20 MB.");
  const image = await createImageBitmap(file).catch(() => {
    throw new Error("Couldn’t read this picture. Try a PNG, JPEG or WebP file.");
  });
  try {
    const side = Math.min(image.width, image.height);
    const x = (image.width - side) / 2;
    const y = (image.height - side) / 2;
    const canvas = document.createElement("canvas");
    const context = canvas.getContext("2d");
    if (!context) throw new Error("Couldn’t resize this picture.");
    // Even browsers without a WebP encoder can fall back to PNG at the smaller sizes.
    for (const size of [192, 128, 96, 56]) {
      canvas.width = canvas.height = size;
      context.imageSmoothingQuality = "high";
      context.drawImage(image, x, y, side, side, 0, 0, size, size);
      const data = canvas.toDataURL("image/webp", 0.85).split(",")[1];
      if (data && atob(data).length <= 16 * 1024) return data;
    }
    throw new Error("Couldn’t make this picture small enough. Try another one.");
  } finally {
    image.close();
  }
}

export function PicturePicker() {
  const { links } = useLinks();
  const { busy, problem, run } = useAction();
  const input = useRef<HTMLInputElement>(null);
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
          if (file) void run(async () => device.setPicture(await thumbnail(file)));
        }}
      />
      <div className="flex flex-wrap gap-1">
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={busy || !links}
          onClick={() => input.current?.click()}
        >
          {busy ? "Saving…" : links?.picture ? "Change picture" : "Add picture"}
        </Button>
        {links?.picture ? (
          <Button
            type="button"
            size="sm"
            variant="ghost"
            disabled={busy}
            onClick={() => void run(() => device.setPicture(null))}
          >
            Remove picture
          </Button>
        ) : null}
      </div>
      <Problem>{problem}</Problem>
    </>
  );
}
