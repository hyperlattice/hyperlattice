import { memo, type ComponentProps } from "react";

import { cn } from "../../lib/utils";
import { Initial } from "../Initial";
import { dropPicture, usePicture } from "../links";

/** Only show a picture when we know the person's key. Names can be shared. */
export const Avatar = memo(function Avatar({
  person,
  ...props
}: ComponentProps<typeof Initial> & { person: string | undefined }) {
  const picture = usePicture(person);
  if (picture === null) return <Initial {...props} />;
  return (
    <img
      src={picture}
      decoding="async"
      // Their name is always beside it.
      alt=""
      draggable={false}
      // Another version of the app may send one that is not square.
      className={cn("object-cover", props.className)}
      style={props.asleep ? { filter: "grayscale(1)", opacity: 0.45 } : undefined}
      onError={() => dropPicture(picture)}
    />
  );
});
