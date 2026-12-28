import { type ComponentProps, useEffect, useState } from "react";

import { Initial } from "../Initial";
import { readPicture, usePictureHash } from "../links";

type Props = ComponentProps<typeof Initial>;

/** Only show a picture when we know the person's key. Names can be shared. */
export function Avatar({ person, ...props }: Props & { person: string | undefined }) {
  const hash = usePictureHash(person);
  return hash ? <Picture key={hash} hash={hash} {...props} /> : <Initial {...props} />;
}

function Picture({ hash, ...props }: Props & { hash: string }) {
  const [src, setSrc] = useState<string | null>(null);
  useEffect(() => {
    void readPicture(hash).then(setSrc);
  }, [hash]);
  if (!src) return <Initial {...props} />;
  return (
    <img
      src={src}
      alt=""
      draggable={false}
      className={props.className}
      style={props.asleep ? { filter: "grayscale(1)", opacity: 0.45 } : undefined}
      onError={() => setSrc(null)}
    />
  );
}
