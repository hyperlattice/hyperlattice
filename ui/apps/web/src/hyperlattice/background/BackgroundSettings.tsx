import { ImageIcon, UploadIcon } from "lucide-react";
import {
  type ClipboardEvent,
  type CSSProperties,
  type DragEvent,
  type ReactNode,
  useEffect,
  useId,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import { Button } from "../../components/ui/button";
import {
  Select,
  SelectItem,
  SelectPopup,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { Spinner } from "../../components/ui/spinner";
import { Switch } from "../../components/ui/switch";
import { Textarea } from "../../components/ui/textarea";
import {
  SettingResetButton,
  SettingsRow,
  SettingsSection,
} from "../../components/settings/settingsLayout";
import { useSearchableSetting } from "../../components/settings/settingsSearch";
import { useMediaQuery } from "../../hooks/useMediaQuery";
import { cn } from "../../lib/utils";
import { type Backdrop, createBackdrop } from "./backdrop";
import { ACCEPT, FileProblem, forgetOtherFiles, isKept, keepFile } from "./files";
import { isBroken, subscribeBroken } from "./layer";
import {
  type BackgroundOptions,
  DEFAULTS,
  getOptions,
  isShown,
  LIMITS,
  MAX_TEXT_LENGTH,
  type Own,
  type SceneName,
  setOptions,
  subscribeOptions,
} from "./options";

const useOptions = () => useSyncExternalStore(subscribeOptions, getOptions);

/** A background in a box of its own. It renders once: the frames are not React's. */
function Picture({ options, rate }: { options: BackgroundOptions; rate: number }) {
  const [backdrop, setBackdrop] = useState<Backdrop | null>(null);
  const [attach] = useState(() => (host: HTMLElement | null) => {
    if (host === null) return;
    const made = createBackdrop(host, { rate });
    setBackdrop(made);
    return () => {
      made.close();
      setBackdrop(null);
    };
  });
  useEffect(() => backdrop?.update(options), [backdrop, options]);
  return <div ref={attach} aria-hidden data-backdrop="" className="absolute inset-0" />;
}

const SCENE_NAMES: ReadonlyArray<readonly [SceneName, string]> = [
  ["lattice", "Lattice"],
  ["stars", "Night sky"],
  ["waves", "Waves"],
  ["contours", "Contours"],
  ["rain", "Rain"],
];

const THUMBNAILS = Object.fromEntries(
  SCENE_NAMES.map(([show]) => [show, { ...DEFAULTS, show, size: 7, strength: 90 }]),
) as Record<SceneName, BackgroundOptions>;

function Tile({
  name,
  active,
  className,
  onChoose,
  children,
}: {
  name: string;
  active: boolean;
  className?: string;
  onChoose: () => void;
  children?: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-pressed={active}
      onClick={onChoose}
      className={cn(
        "flex min-w-0 cursor-pointer flex-col items-stretch gap-1.5 rounded-xl border p-2 outline-none transition-colors focus-visible:outline-2 focus-visible:outline-solid focus-visible:-outline-offset-7 focus-visible:outline-foreground/60",
        active
          ? "border-transparent bg-accent/30 ring-2 ring-inset ring-ring forced-colors:bg-[Highlight]"
          : "border-border/70 bg-card/60 hover:bg-accent/10",
        className,
      )}
    >
      <span className="relative block h-24 overflow-hidden rounded-lg border border-border/60 bg-background">
        {children}
      </span>
      <span
        className={cn(
          "truncate text-center text-xs font-medium",
          active ? "text-foreground" : "text-muted-foreground",
        )}
      >
        {name}
      </span>
    </button>
  );
}

function SliderRow({
  title,
  description,
  option,
  unit,
  value,
}: {
  title: string;
  description: string;
  option: keyof typeof LIMITS;
  unit: string;
  value: number;
}) {
  const id = useId();
  const { min, max, step } = LIMITS[option];
  const ratio = (value - min) / (max - min);
  return (
    <SettingsRow
      title={title}
      description={description}
      resetAction={
        value === DEFAULTS[option] ? null : (
          <SettingResetButton
            ariaLabel={`Reset ${title.toLowerCase()} to default`}
            onClick={() => setOptions({ [option]: DEFAULTS[option] })}
          />
        )
      }
      control={
        <div className="flex w-full items-center gap-3 sm:w-52">
          <output
            htmlFor={id}
            className="min-w-12 rounded-md bg-muted px-2 py-1 text-center font-mono text-xs font-medium tabular-nums text-foreground"
          >
            {value}
            {unit}
          </output>
          <input
            id={id}
            type="range"
            aria-label={title}
            aria-valuetext={`${value}${unit}`}
            className="settings-slider min-w-0 flex-1"
            min={min}
            max={max}
            step={step}
            value={value}
            style={
              {
                "--settings-slider-progress": `${ratio * 100}%`,
                "--settings-slider-fill-offset": `${0.5 - ratio}rem`,
              } as CSSProperties
            }
            onChange={(event) => setOptions({ [option]: Number(event.currentTarget.value) })}
          />
        </div>
      }
    />
  );
}

function SwitchRow({
  title,
  description,
  checked,
  onChange,
}: {
  title: string;
  description: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <SettingsRow
      title={title}
      description={description}
      control={
        <Switch
          aria-label={title}
          checked={checked}
          onCheckedChange={(next) => onChange(Boolean(next))}
        />
      }
    />
  );
}

/** What the picture will look like: Settings covers the app, so it can't be seen there. */
function Preview({ options }: { options: BackgroundOptions }) {
  const inChat = options.area === "chat";
  return (
    <div
      aria-hidden
      className="relative flex h-52 overflow-hidden rounded-xl border border-border/70 bg-background"
    >
      <Picture options={options} rate={24} />
      <div
        className={cn(
          "relative flex w-1/5 flex-col gap-2 border-e border-border/60 p-3",
          inChat ? "bg-sidebar" : "bg-sidebar/80",
        )}
      >
        {["w-3/4", "w-full", "w-2/3", "w-5/6"].map((width) => (
          <span key={width} className={cn("h-2 rounded-full bg-sidebar-foreground/20", width)} />
        ))}
      </div>
      <div className="relative flex min-w-0 flex-1 flex-col items-center p-3">
        <div className="flex w-3/5 flex-1 flex-col gap-2.5 rounded-lg bg-background/75 p-3">
          <span className="ms-auto rounded-lg bg-message px-2.5 py-1.5 text-xs text-message-foreground">
            Make it feel like ours
          </span>
          <span className="text-xs text-foreground">Text stays easy to read on top of it.</span>
          <span className="mt-auto h-8 rounded-lg border border-border/70 bg-card" />
        </div>
      </div>
    </div>
  );
}

/** Choosing a file, or pasting ASCII art. */
function OwnPanel({
  own,
  working,
  problem,
  onFile,
  onOwn,
}: {
  own: Own | null;
  working: boolean;
  problem: string | null;
  onFile: (file: File) => void;
  onOwn: (own: Own | null) => void;
}) {
  const picker = useRef<HTMLInputElement>(null);
  const art = own?.kind === "text" ? own.text : "";
  return (
    <div className="grid gap-3 px-3 py-3 sm:grid-cols-2 sm:px-4">
      <div className="flex min-h-36 flex-col items-center justify-center gap-2 rounded-xl border border-dashed border-border px-4 py-4 text-center">
        <p className="max-w-full truncate text-sm font-medium text-foreground">
          {own !== null && own.kind !== "text" ? own.name || "Your file" : "A picture or a video"}
        </p>
        <p className="text-xs text-pretty text-muted-foreground">
          Drop or paste an image, a GIF, or an MP4 or WebM video.
        </p>
        <div className="flex items-center gap-2">
          <Button
            size="xs"
            variant="outline"
            disabled={working}
            onClick={() => picker.current?.click()}
          >
            {working ? <Spinner /> : <UploadIcon />}
            Choose a file
          </Button>
          {own === null ? null : (
            <Button size="xs" variant="ghost" disabled={working} onClick={() => onOwn(null)}>
              Remove
            </Button>
          )}
        </div>
        <input
          ref={picker}
          type="file"
          accept={ACCEPT}
          aria-label="Choose a background file"
          className="hidden"
          onChange={(event) => {
            const file = event.currentTarget.files?.[0];
            event.currentTarget.value = "";
            if (file) onFile(file);
          }}
        />
      </div>
      <Textarea
        aria-label="ASCII art"
        placeholder={"Or paste ASCII art\n\n    /\\\n  <    >\n    \\/"}
        spellCheck={false}
        wrap="off"
        maxLength={MAX_TEXT_LENGTH}
        value={art}
        className="[&_textarea]:h-36 [&_textarea]:field-sizing-fixed [&_textarea]:font-mono [&_textarea]:text-2xs [&_textarea]:leading-tight [&_textarea]:whitespace-pre"
        onChange={(event) => {
          const text = event.currentTarget.value;
          onOwn(text.trim() === "" ? null : { kind: "text", text });
        }}
      />
      {problem === null ? null : (
        <p role="alert" className="text-xs text-destructive-foreground sm:col-span-2">
          {problem}
        </p>
      )}
    </div>
  );
}

export function BackgroundSettings() {
  const setting = useSearchableSetting()("background");
  const options = useOptions();
  const broken = useSyncExternalStore(subscribeBroken, isBroken);
  const calm = useMediaQuery("(prefers-reduced-motion: reduce)");
  const [working, setWorking] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [dropping, setDropping] = useState(false);
  const { show, own } = options;
  const isOwn = show === "own";
  const shown = isShown(options);
  const isText = isOwn && own?.kind === "text";
  const isFile = isOwn && own !== null && !isText;
  // Pasted art is as large as the window lets it be.
  const characters = shown && !isText && (!isFile || options.ascii);
  const moves = shown && !(isFile && own.kind === "image") && !(isText && !options.drift);

  const chooseOwn = (next: Own | null) => {
    const saved = setOptions({ show: "own", own: next });
    const id = next === null || next.kind === "text" ? null : next.id;
    void forgetOtherFiles(id);
    setProblem(
      saved && (id === null || isKept(id))
        ? null
        : "There was no space to keep this, so it is gone when you close the app.",
    );
  };
  const useFile = async (file: File) => {
    setWorking(true);
    setProblem(null);
    try {
      chooseOwn(await keepFile(file));
    } catch (cause) {
      setOptions({ show: "own" });
      setProblem(
        cause instanceof FileProblem ? cause.message : `${file.name} could not be opened.`,
      );
    }
    setWorking(false);
  };

  const paste = (event: ClipboardEvent) => {
    const file = event.clipboardData.files[0];
    if (file) {
      event.preventDefault();
      void useFile(file);
    } else if (!(event.target instanceof HTMLTextAreaElement) && isOwn) {
      const text = event.clipboardData.getData("text/plain");
      if (text.trim() !== "") chooseOwn({ kind: "text", text: text.slice(0, MAX_TEXT_LENGTH) });
    }
  };
  const hasFile = (event: DragEvent) => event.dataTransfer.types.includes("Files");

  return (
    <SettingsSection
      id={setting.id}
      title={setting.title}
      variant="plain"
      description="Moving ASCII art or your own picture behind the app. Only you see it."
      onPaste={paste}
      onDragOver={(event) => {
        if (!hasFile(event)) return;
        event.preventDefault();
        setDropping(true);
      }}
      onDragLeave={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDropping(false);
      }}
      onDrop={(event) => {
        if (!hasFile(event)) return;
        event.preventDefault();
        setDropping(false);
        const file = event.dataTransfer.files[0];
        if (file) void useFile(file);
      }}
    >
      <div className="space-y-3">
        <div role="group" aria-label="Background" className="grid grid-cols-2 gap-3 sm:grid-cols-4">
          <Tile
            name="None"
            active={show === "none"}
            onChoose={() => setOptions({ show: "none" })}
          />
          {SCENE_NAMES.map(([scene, name]) => (
            <Tile
              key={scene}
              name={name}
              active={show === scene}
              onChoose={() => setOptions({ show: scene })}
            >
              <Picture options={THUMBNAILS[scene]} rate={12} />
            </Tile>
          ))}
          <Tile
            name="Your own"
            active={isOwn || dropping}
            className="col-span-2"
            onChoose={() => setOptions({ show: "own" })}
          >
            {own === null ? (
              <span className="flex size-full items-center justify-center gap-2 text-xs text-muted-foreground">
                <ImageIcon className="size-4" />
                Picture, GIF, video or ASCII art
              </span>
            ) : (
              <Picture options={{ ...options, show: "own", size: 7, blur: 0 }} rate={12} />
            )}
          </Tile>
        </div>
        {shown && !broken ? <Preview options={options} /> : null}
        {isOwn ? (
          <OwnPanel
            own={own}
            working={working}
            problem={
              problem ??
              (broken && own !== null
                ? "This file can't be shown any more. Choose it again."
                : null)
            }
            onFile={(file) => void useFile(file)}
            onOwn={chooseOwn}
          />
        ) : null}
        {shown ? (
          <div>
            {isFile ? (
              <SwitchRow
                title="Fit whole picture"
                description="Keep the original proportions. Leave space at the edges instead of cropping."
                checked={options.fit === "contain"}
                onChange={(fit) => setOptions({ fit: fit ? "contain" : "cover" })}
              />
            ) : null}
            {isFile ? (
              <SwitchRow
                title="Turn into ASCII"
                description="Draw the picture with characters. GIFs and videos keep moving."
                checked={options.ascii}
                onChange={(ascii) => setOptions({ ascii })}
              />
            ) : null}
            {isFile && options.ascii ? (
              <SwitchRow
                title="Keep its colors"
                description="When off, it takes the colors of your theme."
                checked={options.colors}
                onChange={(colors) => setOptions({ colors })}
              />
            ) : null}
            {isText ? (
              <SwitchRow
                title="Drift"
                description="Let the art float a little."
                checked={options.drift}
                onChange={(drift) => setOptions({ drift })}
              />
            ) : null}
            {calm && moves ? (
              <SwitchRow
                title="Move anyway"
                description="Your system asks for less motion, so the background stands still."
                checked={options.motion}
                onChange={(motion) => setOptions({ motion })}
              />
            ) : null}
            <SliderRow
              title="Strength"
              description="How much of it shows. Lower values are easier on the eyes."
              option="strength"
              unit="%"
              value={options.strength}
            />
            {moves ? (
              <SliderRow
                title="Speed"
                description="At 0% it stands still."
                option="speed"
                unit="%"
                value={options.speed}
              />
            ) : null}
            {characters ? (
              <SliderRow
                title="Size of characters"
                description="Small ones show more detail."
                option="size"
                unit="px"
                value={options.size}
              />
            ) : null}
            {isFile && !options.ascii ? (
              <SliderRow
                title="Blur"
                description="Softens the picture behind your text."
                option="blur"
                unit="px"
                value={options.blur}
              />
            ) : null}
            <SettingsRow
              title="Show it in"
              description="The whole window, or only behind the chat."
              control={
                <div className="w-full sm:w-40">
                  <Select
                    value={options.area}
                    onValueChange={(area) => {
                      if (area === "window" || area === "chat") setOptions({ area });
                    }}
                  >
                    <SelectTrigger size="sm" className="w-full min-w-0" aria-label="Show it in">
                      <SelectValue>
                        {options.area === "window" ? "Whole window" : "Chat only"}
                      </SelectValue>
                    </SelectTrigger>
                    <SelectPopup align="end" alignItemWithTrigger={false}>
                      <SelectItem value="window">Whole window</SelectItem>
                      <SelectItem value="chat">Chat only</SelectItem>
                    </SelectPopup>
                  </Select>
                </div>
              }
            />
          </div>
        ) : null}
      </div>
    </SettingsSection>
  );
}

/** For the themes, where people look for this too. */
export function BackgroundLink() {
  const { id } = useSearchableSetting()("background");
  return (
    <p className="px-3 text-xs text-muted-foreground sm:px-4">
      A theme changes the colors. For moving art or a picture of your own,{" "}
      <button
        type="button"
        className="cursor-pointer font-medium text-foreground underline underline-offset-2"
        onClick={() => {
          const section = document.getElementById(id);
          section?.scrollIntoView({ block: "start" });
          section?.focus({ preventScroll: true });
        }}
      >
        choose a background
      </button>
      .
    </p>
  );
}
