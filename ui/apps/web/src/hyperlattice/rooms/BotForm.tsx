import {
  type BotId,
  roomAgent,
  roomAgentUrl,
  type RoomBot,
  roomProvider,
  roomProviders,
} from "@t3tools/contracts";
import { CheckIcon, CopyIcon } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";

import { Button } from "../../components/ui/button";
import {
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../../components/ui/dialog";
import { Input } from "../../components/ui/input";
import {
  Select,
  SelectItem,
  SelectPopup,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { useCopyToClipboard } from "../../hooks/useCopyToClipboard";
import { useAction } from "../links";
import { Hint, Problem } from "../people/parts";
import { freeName, participantOf, useParticipants } from "./agents";
import { Delete } from "./Delete";
import { newBotId, theRoom, useRooms } from "./rooms";

const ASK_GROK =
  "Make a routine with a webhook trigger. Each time it runs, do what `instructions` in the request's JSON body says.";

type Provider = keyof typeof roomProviders;
const WAYS = [
  ["agent", "Your subscriptions"],
  ["key", "API key"],
  ["webhook", "Webhook"],
] as const;

/** How an AI takes part. It is shown in place of the group chat's form. */
export function BotForm({
  bot,
  back,
  onSaved,
  onDeleted,
}: {
  /** `null` for a new one. */
  bot: RoomBot | null;
  back: () => void;
  onSaved: (id: BotId) => void;
  onDeleted: (id: BotId) => void;
}) {
  const [id] = useState(() => bot?.id ?? newBotId());
  const saved = roomProvider(bot?.url ?? "");
  const savedAgent = roomAgent(bot?.url ?? "");
  const all = useRooms();
  const others = all?.bots.filter((other) => other.id !== id) ?? [];
  const participants = useParticipants();
  const [way, setWay] = useState<(typeof WAYS)[number][0]>(
    saved ? "key" : bot && !savedAgent ? "webhook" : "agent",
  );
  const [provider, setProvider] = useState<Provider>(saved?.id ?? "chatgpt");
  // Agents can still be on their way when this opens.
  const [picked, setPicked] = useState(savedAgent);
  const usual = participants[0];
  const agent =
    picked ?? (usual ? { instanceId: usual.agent.instanceId, model: usual.model } : null);
  const participant = agent ? participantOf({ url: roomAgentUrl(agent) }, participants) : null;
  const [model, setModel] = useState<string>(saved?.model ?? roomProviders.chatgpt.model);
  const [typed, setTyped] = useState<string | null>(bot?.name ?? null);
  const proposed =
    way === "webhook"
      ? ""
      : way === "key"
        ? roomProviders[provider].name
        : participant?.agent.displayName;
  const name = typed ?? (proposed ? freeName(proposed, others) : "");
  const [url, setUrl] = useState(bot?.url ?? "");
  const [key, setKey] = useState("");
  const [deleted, setDeleted] = useState<RoomBot | null>(null);
  const { busy, problem, run } = useAction();
  const urlField = useId();
  const keyField = useId();
  const modelField = useId();
  const chats = all?.rooms.filter(({ bots }) => bots.includes(id)).length ?? 0;
  const save = () =>
    run(() =>
      theRoom.saveBot({
        id,
        name: name.trim(),
        url:
          way === "webhook"
            ? url.trim()
            : way === "key"
              ? `ai://${provider}/${model.trim()}`
              : roomAgentUrl(agent!),
        key: way === "agent" || key.trim() === "" ? null : key.trim(),
      }),
    );
  return (
    <DialogPopup className="max-w-md">
      <DialogHeader>
        <DialogTitle>{bot ? `Edit ${bot.name}` : "Add an AI"}</DialogTitle>
        <DialogDescription>
          Choose how to connect this participant. Use its name after @ in the chat.
        </DialogDescription>
      </DialogHeader>
      <form
        className="contents"
        onSubmit={(event) => {
          event.preventDefault();
          void save().then((done) => done && onSaved(id));
        }}
      >
        <DialogPanel>
          <Choice
            label="How to connect"
            options={WAYS}
            value={way}
            onChange={(next) => {
              setWay(next);
              setKey("");
              setUrl("");
              setTyped(null);
            }}
          />
          {way === "agent" ? (
            participants.length === 0 ? (
              <Hint>
                No AI is signed in here. Sign in to Claude, Codex, Cursor or Antigravity in
                Settings, or use an API key.
              </Hint>
            ) : (
              <Choice
                label="AI"
                options={participants.map(
                  ({ agent }) => [agent.instanceId as string, agent.displayName] as const,
                )}
                value={agent?.instanceId ?? null}
                onChange={(next) => {
                  const chosen = participants.find(({ agent }) => agent.instanceId === next);
                  if (!chosen) return;
                  setPicked({ instanceId: next, model: chosen.model });
                  setTyped(null);
                }}
              />
            )
          ) : way === "key" ? (
            <Choice
              label="Service"
              options={(["chatgpt", "gemini"] as const).map(
                (id) => [id, roomProviders[id].name] as const,
              )}
              value={provider}
              onChange={(next) => {
                setProvider(next);
                setKey("");
                setModel(roomProviders[next].model);
                setTyped(null);
              }}
            />
          ) : null}
          <NameField value={name} placeholder="Grok" onChange={setTyped} />
          {way === "agent" ? (
            agent && participant ? (
              <div className="space-y-1.5">
                <span id={modelField} className="font-medium text-sm">
                  Model
                </span>
                <Select
                  value={agent.model}
                  items={participant.models.map(({ slug, name }) => ({ value: slug, label: name }))}
                  onValueChange={(next) =>
                    next !== null && setPicked({ instanceId: agent.instanceId, model: next })
                  }
                >
                  <SelectTrigger aria-labelledby={modelField}>
                    <SelectValue />
                  </SelectTrigger>
                  <SelectPopup>
                    {participant.models.map(({ slug, name }) => (
                      <SelectItem key={slug} value={slug}>
                        {name}
                      </SelectItem>
                    ))}
                  </SelectPopup>
                </Select>
                <p className="text-muted-foreground text-xs">
                  {participant.billed
                    ? `Runs on ${participant.plan}, on this computer. That is not a subscription: each answer is billed. Sign in with your plan in Settings to use that instead.`
                    : `Runs on ${participant.plan}, on this computer. It needs no key, and its answers count towards that plan's limits.`}
                </p>
              </div>
            ) : null
          ) : way === "key" ? (
            <label className="block space-y-1 text-sm">
              Model ID
              <Input
                value={model}
                onChange={(e) => setModel(e.target.value)}
                maxLength={120}
                pattern="[a-zA-Z0-9._\-]+"
              />
              <span className="text-xs text-muted-foreground">
                Uses the {provider === "chatgpt" ? "OpenAI" : "Gemini"} API. API usage is billed
                separately from app subscriptions.
              </span>
            </label>
          ) : (
            <>
              <section
                aria-label="With Grok Bot"
                className="space-y-2 rounded-lg border border-border/65 p-3"
              >
                <h3 className="font-medium text-sm">With Grok Bot</h3>
                <p className="text-muted-foreground text-xs">Send it this:</p>
                <CopyText text={ASK_GROK} />
                <p className="text-muted-foreground text-xs">
                  Then open that routine's Webhook section in Grok, and copy its address and key
                  here. Any other bot that takes a webhook works the same way.
                </p>
              </section>
              <div className="space-y-1.5">
                <label htmlFor={urlField} className="font-medium text-sm">
                  Webhook address
                </label>
                <Input
                  id={urlField}
                  value={url}
                  inputMode="url"
                  autoComplete="off"
                  spellCheck={false}
                  maxLength={2000}
                  placeholder="https://"
                  onChange={(event) => setUrl(event.currentTarget.value)}
                />
              </div>
            </>
          )}
          {way === "agent" ? null : (
            <div className="space-y-1.5">
              <label htmlFor={keyField} className="font-medium text-sm">
                {way === "webhook" ? "Key" : "API key"}
              </label>
              <Input
                id={keyField}
                type="password"
                value={key}
                autoComplete="off"
                maxLength={4000}
                placeholder={bot?.hasKey ? "Leave empty to keep the saved key" : ""}
                onChange={(event) => setKey(event.currentTarget.value)}
              />
              <p className="text-muted-foreground text-xs">
                Stored on this computer and sent only to the selected service.
              </p>
            </div>
          )}
          {way !== "webhook" ? (
            <p className="text-xs text-muted-foreground">
              When called, this AI receives your message and up to 20 recent messages from the
              group.
            </p>
          ) : (
            <ul className="list-disc space-y-1 rounded-lg bg-warning/10 py-2 ps-6 pe-3 text-xs">
              <li>A bot sees the last 20 messages of the chats it is in.</li>
              <li>Each message to a bot is a run on its plan.</li>
              <li>
                A bot on the internet answers through a temporary Cloudflare address. It is open for
                a day after the last call.
              </li>
            </ul>
          )}
        </DialogPanel>
        <DialogFooter>
          <div className="w-full space-y-2">
            <Problem>{problem}</Problem>
            <div className="flex gap-2">
              {bot ? (
                <Button
                  variant="destructive-outline"
                  disabled={busy}
                  onClick={() => setDeleted(bot)}
                >
                  Delete…
                </Button>
              ) : null}
              <span className="flex-1" />
              <Button variant="outline" disabled={busy} onClick={back}>
                Back
              </Button>
              <Button
                type="submit"
                disabled={
                  busy ||
                  name.trim() === "" ||
                  (way === "webhook"
                    ? url.trim() === ""
                    : way === "agent"
                      ? agent === null
                      : !model.trim() || (!key.trim() && (!bot?.hasKey || saved?.id !== provider)))
                }
              >
                {busy ? "Saving…" : bot ? "Save" : "Add"}
              </Button>
            </div>
          </div>
        </DialogFooter>
      </form>
      <Delete
        what={deleted}
        remove={() => theRoom.removeBot(id)}
        close={() => setDeleted(null)}
        onDeleted={() => onDeleted(id)}
      >
        {chats === 0 ? "" : `It leaves ${chats === 1 ? "1 group chat" : `${chats} group chats`}. `}
        What it wrote stays. {savedAgent ? "You stay signed in to it." : "Its key is deleted here."}
      </Delete>
    </DialogPopup>
  );
}

function Choice<Value extends string>({
  label,
  options,
  value,
  onChange,
}: {
  label: string;
  options: readonly (readonly [Value, string])[];
  value: Value | null;
  onChange: (value: Value) => void;
}) {
  return (
    <div role="group" aria-label={label} className="flex flex-wrap gap-1">
      {options.map(([id, name]) => (
        <Button
          key={id}
          type="button"
          size="sm"
          variant={value === id ? "default" : "outline"}
          aria-pressed={value === id}
          onClick={() => id !== value && onChange(id)}
        >
          {name}
        </Button>
      ))}
    </div>
  );
}

/** The name comes first in both forms of the dialog. */
export function NameField({
  value,
  placeholder,
  onChange,
}: {
  value: string;
  placeholder: string;
  onChange: (value: string) => void;
}) {
  const id = useId();
  const field = useRef<HTMLInputElement>(null);
  // The button that led to this form is gone, and the focus with it.
  useEffect(() => field.current?.focus(), []);
  return (
    <div className="space-y-1.5">
      <label htmlFor={id} className="font-medium text-sm">
        Name
      </label>
      <Input
        ref={field}
        id={id}
        value={value}
        maxLength={40}
        autoComplete="off"
        placeholder={placeholder}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
    </div>
  );
}

function CopyText({ text }: { text: string }) {
  const { copyToClipboard, isCopied } = useCopyToClipboard();
  return (
    <button
      type="button"
      aria-label="Copy the text for Grok Bot"
      onClick={() => copyToClipboard(text)}
      className="group flex w-full cursor-pointer items-start gap-3 rounded-lg border border-border/65 bg-muted/40 px-3 py-2 text-left outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
    >
      <span className="min-w-0 flex-1 text-xs">{text}</span>
      {isCopied ? (
        <CheckIcon className="size-4 shrink-0 text-success-foreground" />
      ) : (
        <CopyIcon className="size-4 shrink-0 text-muted-foreground group-hover:text-foreground" />
      )}
    </button>
  );
}
