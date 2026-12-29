import {
  editBoard,
  type BoardEdit,
  type BoardPoint,
  type BoardStroke,
  type LivePeer,
  type LivePeerId,
} from "@t3tools/contracts";
import { CheckIcon, CopyIcon, DownloadIcon, MousePointer2Icon, PenIcon, Undo2Icon } from "lucide-react";
import { memo, useEffect, useRef, useState, type PointerEvent } from "react";
import { Button } from "../components/ui/button";
import { Dialog, DialogPopup, DialogTitle } from "../components/ui/dialog";
import { hueOf } from "./Initial";
import type { LiveSession } from "./liveSession";

type Props = {
  session: Pick<LiveSession, "subscribe" | "send">;
  connected: boolean;
  ready: boolean;
  visible: boolean;
  peers: readonly LivePeer[];
  close: () => void;
};

const colors = {
  Slate: "#1e293b",
  Blue: "#2563eb",
  Rose: "#be123c",
  Green: "#047857",
  Orange: "#c2410c",
};
type Ink = BoardStroke["ink"];

// Repaint only the ink. Peer names, cursors and application chrome must stay out of exports.
export function boardImage(strokes: readonly BoardStroke[]) {
  const canvas = document.createElement("canvas");
  canvas.width = 2000;
  canvas.height = 1250;
  const context = canvas.getContext("2d");
  if (!context) throw new Error("A drawing surface is unavailable.");
  context.fillStyle = "white";
  context.fillRect(0, 0, canvas.width, canvas.height);
  context.scale(2, 2);
  context.lineWidth = 5;
  context.lineJoin = context.lineCap = "round";
  for (const { ink, points } of strokes) {
    const first = points[0];
    if (!first) continue;
    context.beginPath();
    if (points.length === 1) {
      context.fillStyle = colors[ink];
      context.arc(first.x, first.y, context.lineWidth / 2, 0, 2 * Math.PI);
      context.fill();
      continue;
    }
    context.strokeStyle = colors[ink];
    context.moveTo(first.x, first.y);
    for (let i = 1; i < points.length; i++) context.lineTo(points[i]!.x, points[i]!.y);
    context.stroke();
  }
  return new Promise<Blob>((resolve, reject) =>
    canvas.toBlob((png) => (png ? resolve(png) : reject(new Error("PNG export failed."))), "image/png"),
  );
}

function ExportDrawing({ strokes }: { strokes: readonly BoardStroke[] }) {
  const [status, setStatus] = useState("");
  const [busy, setBusy] = useState(false);
  const exportImage = async (copy: boolean) => {
    setBusy(true);
    setStatus("");
    try {
      if (copy) {
        // Initiate the clipboard operation within the user gesture, including on WebKit.
        await navigator.clipboard.write([new ClipboardItem({ "image/png": boardImage(strokes) })]);
        setStatus("Copied. Paste the drawing into a message to ask an agent about it.");
      } else {
        const url = URL.createObjectURL(await boardImage(strokes));
        window.setTimeout(() => URL.revokeObjectURL(url), 30_000);
        const link = document.createElement("a");
        link.href = url;
        link.download = `whiteboard-${Date.now()}.png`;
        link.click();
        setStatus("PNG download started.");
      }
    } catch {
      setStatus(copy ? "Couldn’t copy the drawing. Try Save PNG." : "Couldn’t save the drawing.");
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="flex flex-wrap items-center gap-1">
      {typeof ClipboardItem !== "undefined" && typeof navigator.clipboard?.write === "function" && (
        <Button size="sm" variant="ghost" disabled={busy} onClick={() => void exportImage(true)}>
          <CopyIcon /> Copy drawing
        </Button>
      )}
      <Button size="sm" variant="ghost" disabled={busy} onClick={() => void exportImage(false)}>
        <DownloadIcon /> Save PNG
      </Button>
      <span className="text-xs text-muted-foreground" role="status">{status}</span>
    </div>
  );
}

// A moving cursor or a new sample only affects the line being drawn.
const Line = memo(function Line({ stroke }: { stroke: BoardStroke }) {
  const first = stroke.points[0];
  if (first && stroke.points.length === 1) {
    return <circle cx={first.x} cy={first.y} r="2.5" fill={colors[stroke.ink]} />;
  }
  return (
    <polyline
      fill="none"
      stroke={colors[stroke.ink]}
      strokeWidth="5"
      strokeLinecap="round"
      strokeLinejoin="round"
      points={stroke.points.map(({ x, y }) => x + "," + y).join(" ")}
    />
  );
});

type State = {
  self: LivePeerId;
  strokes: readonly BoardStroke[];
  pending: readonly BoardEdit[];
};

export function Whiteboard({ connected, ready, close, ...props }: Props) {
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <DialogPopup className="max-w-4xl gap-3 overflow-y-auto p-4">
        <DialogTitle>Shared whiteboard</DialogTitle>
        {connected && ready ? (
          <Surface {...props} />
        ) : connected ? (
          <p role="status" className="text-sm text-muted-foreground">
            This device hasn’t offered a whiteboard for this thread yet.
          </p>
        ) : (
          <p role="status" className="text-sm text-muted-foreground">
            Offline or connecting. Drawing is paused until this thread reconnects.
          </p>
        )}
        <p className="text-xs text-muted-foreground">
          Shared with people in this thread. Keeps recent strokes until everyone disconnects or
          access changes. Nothing is saved in chat.
        </p>
      </DialogPopup>
    </Dialog>
  );
}

function Surface({ session, visible, peers }: Omit<Props, "connected" | "ready" | "close">) {
  const [state, setState] = useState<State | null>(null);
  const [ink, setInk] = useState<Ink>("Blue");
  const [pointer, setPointer] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [cursors, setCursors] = useState(new Map<LivePeerId, BoardPoint>());
  const drag = useRef<number | null>(null);
  const last = useRef(-Infinity);
  useEffect(() => {
    const timers = new Map<LivePeerId, ReturnType<typeof setTimeout>>();
    const sync = () => session.send({ type: "boardSync" });
    const retry = setInterval(sync, 3000);
    const unsubscribe = session.subscribe((event) => {
      if (event.type === "boardSync") {
        clearInterval(retry);
        setState({ self: event.self, strokes: event.strokes, pending: [] });
        return;
      }
      if (event.type !== "board") return;
      const { author, edit } = event;
      if (edit.tool !== "pointer") {
        setState(
          (prev) =>
            prev && {
              self: prev.self,
              strokes: editBoard(prev.strokes, author, edit),
              pending: author === prev.self ? prev.pending.slice(1) : prev.pending,
            },
        );
      }
      if (!("at" in edit)) return;
      const at = edit.at;
      clearTimeout(timers.get(author));
      const forget = () => {
        timers.delete(author);
        setCursors((prev) => {
          const next = new Map(prev);
          next.delete(author);
          return next;
        });
      };
      if (!at) return forget();
      setCursors((prev) => new Map(prev).set(author, at));
      timers.set(author, setTimeout(forget, 2000));
    });
    sync();
    return () => {
      unsubscribe();
      clearInterval(retry);
      for (const timer of timers.values()) clearTimeout(timer);
    };
  }, [session]);

  if (!state) return <p role="status">Waiting for the thread’s whiteboard…</p>;
  // Show the local pen immediately. Replay unacknowledged edits over the server's ordered stream.
  const strokes = state.pending.reduce(
    (all, edit) => editBoard(all, state.self, edit),
    state.strokes,
  );
  const send = (edit: BoardEdit) => {
    if (!visible) return;
    if (edit.tool !== "pointer") {
      setState((prev) => prev && { ...prev, pending: [...prev.pending, edit] });
    }
    session.send({ type: "board", edit });
  };
  const move = (event: PointerEvent<SVGSVGElement>, phase: "start" | "move" | "end") => {
    if (!visible || !event.isPrimary) return;
    if (phase === "start") {
      if (event.button !== 0) return;
      setConfirm(false);
      drag.current = event.pointerId;
      event.currentTarget.setPointerCapture(event.pointerId);
    }
    const drawing = drag.current === event.pointerId;
    if (phase === "end" && !drawing) return;
    if (phase === "move" && event.timeStamp - last.current < 16) return;
    last.current = event.timeStamp;
    const rect = event.currentTarget.getBoundingClientRect();
    const at = {
      x: Math.round(1000 * Math.min(1, Math.max(0, (event.clientX - rect.left) / rect.width))),
      y: Math.round(625 * Math.min(1, Math.max(0, (event.clientY - rect.top) / rect.height))),
    };
    if (pointer || !drawing) send({ tool: "pointer", at });
    else if (phase === "start") send({ tool: "start", ink, at });
    else send({ tool: "draw", at });
    if (phase === "end") drag.current = null;
  };

  return (
    <>
      {!visible ? (
        <p className="text-sm">View only while hidden. Show your cursor in Live to draw.</p>
      ) : (
        <div className="flex flex-wrap items-center gap-1">
          <Button
            size="icon"
            variant={pointer ? "ghost" : "secondary"}
            aria-label="Pen"
            aria-pressed={!pointer}
            onClick={() => setPointer(false)}
          >
            <PenIcon />
          </Button>
          <Button
            size="icon"
            variant={pointer ? "secondary" : "ghost"}
            aria-label="Point without drawing"
            aria-pressed={pointer}
            onClick={() => setPointer(true)}
          >
            <MousePointer2Icon />
          </Button>
          {(Object.keys(colors) as Ink[]).map((color) => (
            <button
              key={color}
              className="grid size-8 cursor-pointer place-items-center rounded-full text-white"
              style={{ backgroundColor: colors[color] }}
              aria-label={color}
              aria-pressed={ink === color}
              onClick={() => {
                setPointer(false);
                setInk(color);
              }}
            >
              {ink === color && <CheckIcon className="size-4" />}
            </button>
          ))}
          <Button
            className="ms-auto"
            variant="ghost"
            disabled={!strokes.some((s) => s.author === state.self)}
            onClick={() => {
              setConfirm(false);
              send({ tool: "undo" });
            }}
          >
            <Undo2Icon /> Undo mine
          </Button>
          {confirm && (
            <Button variant="ghost" onClick={() => setConfirm(false)}>
              Cancel
            </Button>
          )}
          <Button
            variant="secondary"
            disabled={!strokes.length}
            onClick={() => {
              if (confirm) send({ tool: "clear" });
              setConfirm(!confirm);
            }}
          >
            {confirm ? "Clear for everyone?" : "Clear"}
          </Button>
        </div>
      )}
      <div className="relative mx-auto w-full max-w-[96dvh] overflow-hidden rounded-lg border bg-white">
        <svg
          viewBox="0 0 1000 625"
          aria-label="Shared drawing area"
          className="block w-full touch-none select-none rounded-lg"
          style={{ cursor: visible ? "crosshair" : "default" }}
          onPointerDown={(event) => move(event, "start")}
          onPointerMove={(event) => move(event, "move")}
          onPointerUp={(event) => move(event, "end")}
          onLostPointerCapture={() => {
            drag.current = null;
          }}
          onPointerLeave={() => send({ tool: "pointer", at: null })}
        >
          {strokes.map((stroke, index) => (
            <Line key={index} stroke={stroke} />
          ))}
        </svg>
        {peers.map(({ id, name }) => {
          const at = cursors.get(id);
          if (!at) return null;
          const color = `oklch(0.45 0.13 ${hueOf(name)})`;
          return (
            <div
              key={id}
              className="pointer-events-none absolute"
              style={{ left: at.x / 10 + "%", top: at.y / 6.25 + "%" }}
            >
              <span
                className="absolute -top-2 -left-2 size-4 rounded-full border-2"
                style={{ borderColor: color }}
              />
              <bdi
                className="absolute max-w-28 truncate rounded px-1.5 text-xs text-white"
                style={{
                  backgroundColor: color,
                  [at.x > 500 ? "right" : "left"]: 8,
                  [at.y > 500 ? "bottom" : "top"]: 8,
                }}
              >
                {name}
              </bdi>
            </div>
          );
        })}
      </div>
      {strokes.length > 0 && <ExportDrawing strokes={strokes} />}
    </>
  );
}
