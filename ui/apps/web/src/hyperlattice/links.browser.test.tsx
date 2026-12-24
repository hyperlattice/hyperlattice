import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import { render } from "../../test/render";

// The desktop side gives each link once.
const given = ["hyperlattice://join/abc"];
Object.assign(window, {
  isTauri: true,
  __TAURI_INTERNALS__: {
    invoke: async (command: string) => {
      if (command === "take_link") return given.shift() ?? null;
      throw new Error("The daemon is not running.");
    },
  },
});
const { useLinks } = await import("./links");

function Page() {
  const { invitation, problem } = useLinks();
  return (
    <p>
      {problem} {invitation}
    </p>
  );
}

it("keeps a link from outside the app although the daemon does not answer", async () => {
  await using _ = await render(<Page />);
  await expect
    .element(page.getByText("The daemon is not running. hyperlattice://join/abc"))
    .toBeVisible();
  await vi.waitFor(() => expect(given).toEqual([]));
});
