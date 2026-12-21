import { useState } from "react";
import * as v from "valibot";
import { ConfirmButton, CopyButton, Outcome, useAction } from "./actions";
import { daemon, type Snapshot } from "./daemon";
import { distance } from "./format";
import { isHere } from "./people";
import type { Invitation } from "./protocol";

export function Connections({ snapshot, now }: { snapshot: Snapshot; now: number }) {
  const [invite, setInvite] = useState<Invitation | null>(null);
  const [address, setAddress] = useState("");
  const [code, setCode] = useState("");
  const [link, setLink] = useState("");
  const [key, setKey] = useState("");
  const { busy, progress, run } = useAction();
  const { settings, hub } = snapshot;
  return (
    <>
      <section id="machines" className="stack">
        <h2>Machines</h2>
        {[...snapshot.machines.values()]
          .filter((m) => !isHere(snapshot, m.id))
          .map((m) => (
            <div className="row" key={m.id}>
              <b>{m.name}</b>
              <span className="detail">
                {m.online
                  ? "Online"
                  : m.last_seen
                    ? "Last seen " + distance(m.last_seen, now)
                    : "Offline"}
              </span>
              <ConfirmButton
                label="Unpair"
                question={"Disconnect " + m.name + " and revoke access?"}
                confirm="Unpair"
                disabled={busy}
                onConfirm={() =>
                  void run(async () => {
                    await daemon.unpair(m.id);
                    return "Access revoked.";
                  })
                }
              />
            </div>
          ))}
        <p>
          Invite a machine to connect over Tailscale or an SSH tunnel. An invitation enables
          incoming connections.
        </p>
        <div className="row">
          <button
            type="button"
            disabled={busy}
            onClick={() =>
              void run(async () => {
                setInvite(await daemon.invite());
                return undefined;
              })
            }
          >
            Create one-time code
          </button>
          {settings?.accept_peers && (
            <button
              type="button"
              disabled={busy}
              onClick={() =>
                void run(async () => {
                  await daemon.saveSettings({ ...settings, accept_peers: false });
                  setInvite(null);
                  return "Incoming connections disabled.";
                })
              }
            >
              Stop accepting connections
            </button>
          )}
        </div>
        {invite && Date.parse(invite.expires_at) > now && (
          <div className="card">
            <div className="row">
              <code>{invite.code}</code>
              <CopyButton label="Copy code" text={invite.code} />
            </div>
            {invite.addresses.map((address) => (
              <div key={address} className="row">
                <code>{address}</code>
                <CopyButton text={address} label="Copy address" />
              </div>
            ))}
            <p className="detail">
              Expires at {new Date(invite.expires_at).toLocaleTimeString()}. Share privately.
            </p>
          </div>
        )}
        <label>
          Other machine
          <input
            value={address}
            onChange={(e) => setAddress(e.target.value)}
            placeholder="Tailscale address or ssh://user@host"
          />
        </label>
        <div className="row">
          <input
            aria-label="One-time code"
            type="password"
            autoComplete="off"
            placeholder="One-time code"
            value={code}
            onChange={(e) => setCode(e.target.value)}
          />
          <button
            type="button"
            disabled={busy || !address.trim() || !code.trim()}
            onClick={() =>
              void run(async () => {
                const m = await daemon.join(address.trim(), code.trim());
                setCode("");
                return "Paired with " + m.name + ".";
              })
            }
          >
            Pair
          </button>
        </div>
        <h2>Team hub</h2>
        {hub ? (
          <div className="row">
            <b>{hub.organization}</b> {hub.connected ? "Connected" : "Offline"}
            <ConfirmButton
              label="Leave"
              question="Leave this hub?"
              confirm="Leave"
              disabled={busy}
              onConfirm={() =>
                void run(async () => {
                  await daemon.leaveHub();
                  return "Left hub.";
                })
              }
            />
          </div>
        ) : (
          <div className="row">
            <input
              aria-label="Hub invitation"
              type="password"
              autoComplete="off"
              placeholder="Hub invitation"
              value={link}
              onChange={(e) => setLink(e.target.value)}
            />
            <button
              type="button"
              disabled={busy || !link.trim()}
              onClick={() =>
                void run(async () => {
                  await daemon.joinHub(link.trim());
                  setLink("");
                  return "Joined hub.";
                })
              }
            >
              Join hub
            </button>
          </div>
        )}
        <h2>Exa search</h2>
        <div className="row">
          <input
            aria-label="Exa API key"
            type="password"
            autoComplete="off"
            value={key}
            placeholder="Exa API key"
            onChange={(e) => setKey(e.target.value)}
          />
          <button
            type="button"
            disabled={busy || !key.trim()}
            onClick={() =>
              void run(async () => {
                await daemon.call(
                  { method: "set_search_key", params: { key: key.trim() } },
                  v.null(),
                );
                setKey("");
                return "Key saved.";
              })
            }
          >
            Save key
          </button>
        </div>
        <Outcome of={progress} />
      </section>
    </>
  );
}
